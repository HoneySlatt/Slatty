//! Native Linux builds, from GOG's offline installers: a MojoSetup shell script followed by a zip
//! whose `data/noarch/` folder is the game. As in heroic-gogdl, only the game's files are read out
//! of the zip, each with its own ranged request: nothing else is downloaded and no copy of the
//! installer is kept.

use std::collections::HashMap;
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use futures::StreamExt;
use futures::stream::BoxStream;
use reqwest::Client;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::download::{Begin, enough, nothing_first};
use super::zip::{self, ZipEntry};
use super::{
    Checked, Keeper, Progress, RecordedFile, Seen, leads_inside, refuse_outside, safe_relative,
    synced, synced_on_write,
};
use crate::auth::Tokens;
use crate::error::{Error, Result};
use crate::fsutil;
use crate::http;
use crate::paths::Dirs;

/// Build ids of Linux installs start with this, followed by the installer's version: GOG offers
/// one version only, and an install or update job tells its platform by it.
pub const BUILD_PREFIX: &str = "linux:";
const GAME_DIR: &str = "data/noarch/";
const FILE_CONCURRENCY: usize = 8;
const DOWNLOAD_SUFFIX: &str = ".slatty-dl";
/// Downloaded bytes are inflated and written off the async threads in batches of this size.
const BATCH: usize = 1 << 20;

pub fn is_linux_build(build_id: &str) -> bool {
    build_id.starts_with(BUILD_PREFIX)
}

/// An installer GOG offers for a game or a DLC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installer {
    pub product_id: String,
    pub language: String,
    pub version: String,
    /// GOG's address that hands out a download link.
    pub downlink: String,
}

/// The Linux installers of a game and of its DLC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub title: String,
    pub installers: Vec<Installer>,
    /// Id, name and installers of each DLC that has a Linux installer.
    pub dlcs: Vec<(String, String, Vec<Installer>)>,
}

pub async fn offer(http: &Client, tokens: &Tokens, game_id: &str) -> Result<Offer> {
    let url = format!("https://api.gog.com/products/{game_id}?expand=downloads,expanded_dlcs");
    let raw = http::bytes(
        http.get(url).bearer_auth(tokens.access_token.expose()),
        "listing Linux installers",
    )
    .await?;
    parse_offer(&raw)
}

fn parse_offer(raw: &[u8]) -> Result<Offer> {
    #[derive(Deserialize)]
    struct Product {
        id: serde_json::Value,
        title: String,
        #[serde(default)]
        downloads: Downloads,
        #[serde(default)]
        expanded_dlcs: Vec<Product>,
    }
    #[derive(Deserialize, Default)]
    struct Downloads {
        #[serde(default)]
        installers: Vec<Raw>,
    }
    #[derive(Deserialize)]
    struct Raw {
        os: String,
        language: String,
        version: Option<String>,
        files: Vec<File>,
    }
    #[derive(Deserialize)]
    struct File {
        downlink: String,
    }
    let id = |v: &serde_json::Value| match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    // An installer in several parts is not handled: it is left out on its own, so that the other
    // languages and DLC stay installable. Whether some Linux installer was left out, too.
    let linux = |p: &Product| -> (Vec<Installer>, bool) {
        let all = p.downloads.installers.iter().filter(|i| i.os == "linux");
        let single: Vec<Installer> = all
            .clone()
            .filter_map(|i| match i.files.as_slice() {
                [file] => Some(Installer {
                    product_id: id(&p.id),
                    language: i.language.clone(),
                    version: i.version.clone().unwrap_or_default(),
                    downlink: file.downlink.clone(),
                }),
                _ => None,
            })
            .collect();
        let left_out = all.count() > single.len();
        if left_out {
            tracing::warn!("a Linux installer of {} comes in several parts", p.title);
        }
        (single, left_out)
    };
    let product: Product =
        serde_json::from_slice(raw).map_err(|e| Error::parse("listing Linux installers", e))?;
    let mut dlcs = Vec::new();
    for d in &product.expanded_dlcs {
        let (installers, _) = linux(d);
        if !installers.is_empty() {
            dlcs.push((id(&d.id), d.title.clone(), installers));
        }
    }
    let (installers, left_out) = linux(&product);
    if installers.is_empty() && left_out {
        return Err(Error::Unsupported(format!(
            "the Linux installer of {} comes in several parts",
            product.title
        )));
    }
    Ok(Offer {
        title: product.title.clone(),
        installers,
        dlcs,
    })
}

/// The installer in `language`, else in English, else the first one.
pub fn pick<'a>(installers: &'a [Installer], language: &str) -> Option<&'a Installer> {
    installers
        .iter()
        .find(|i| i.language.eq_ignore_ascii_case(language))
        .or_else(|| installers.iter().find(|i| i.language == "en"))
        .or(installers.first())
}

/// An installer and the game files in its zip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    pub installer: Installer,
    pub entries: Vec<ZipEntry>,
}

impl Part {
    pub fn download_size(&self) -> u64 {
        self.entries.iter().map(|e| e.compressed).sum()
    }

    pub fn disk_size(&self) -> u64 {
        self.entries.iter().map(|e| e.size).sum()
    }
}

/// Reads parts of installers.
pub trait Source: Send + Sync {
    /// Size of installer `part`.
    fn size(&self, part: usize) -> impl Future<Output = Result<u64>> + Send;
    /// Bytes `start..end` of installer `part`, as they arrive.
    fn open(
        &self,
        part: usize,
        start: u64,
        end: u64,
    ) -> impl Future<Output = Result<BoxStream<'static, Result<Vec<u8>>>>> + Send;

    fn read(
        &self,
        part: usize,
        start: u64,
        end: u64,
    ) -> impl Future<Output = Result<Vec<u8>>> + Send {
        async move {
            let want = end.saturating_sub(start) as usize;
            let mut body = self.open(part, start, end).await?;
            let mut out = Vec::with_capacity(want.min(1 << 20));
            // Never more than asked, whatever the server sends.
            while out.len() < want
                && let Some(bytes) = body.next().await
            {
                out.extend(bytes?);
            }
            out.truncate(want);
            Ok(out)
        }
    }
}

/// The game files of installer `part`: the entries under `data/noarch/`, read from its directory.
pub async fn read_entries<S: Source>(source: &S, part: usize) -> Result<Vec<ZipEntry>> {
    read_entries_under(source, part, GAME_DIR).await
}

/// The entries of zip `part` under `root` (`""` for all of them), read from its directory.
pub async fn read_entries_under<S: Source>(
    source: &S,
    part: usize,
    root: &str,
) -> Result<Vec<ZipEntry>> {
    let size = source.size(part).await?;
    let start = size.saturating_sub(zip::TAIL);
    let tail = source.read(part, start, size).await?;
    let dir = zip::directory(&tail, size)?;
    let raw = source.read(part, dir.start, dir.start + dir.len).await?;
    Ok(zip::entries(&dir, &raw)?
        .into_iter()
        .filter(|e| e.name.starts_with(root) && e.name.len() > root.len())
        .collect())
}

/// GOG's installers, through download links asked for when first needed and again when refused.
pub struct GogInstallers {
    http: Client,
    tokens: tokio::sync::Mutex<Tokens>,
    /// To renew the session during a long download.
    dirs: Option<Dirs>,
    downlinks: Vec<String>,
    links: tokio::sync::Mutex<HashMap<usize, Link>>,
}

/// GOG's answer to a file's `downlink`: the address to download it from, and that of its sums.
#[derive(Deserialize)]
struct Downlink {
    downlink: String,
    /// Empty, null or missing when GOG keeps no sums.
    #[serde(default)]
    checksum: Option<String>,
}

/// What GOG hands out for an installer's file.
#[derive(Debug, Clone)]
pub(crate) struct Link {
    url: String,
    /// Exact, as the CDN tells it.
    pub(crate) size: u64,
    /// The last part of the address the CDN serves it from, as given.
    pub(crate) name: String,
    /// Where GOG keeps the file's MD5 sums, when it does.
    pub(crate) checksum: Option<String>,
}

impl GogInstallers {
    pub fn new(http: Client, tokens: Tokens, dirs: Option<&Dirs>, downlinks: Vec<String>) -> Self {
        Self {
            http,
            tokens: tokio::sync::Mutex::new(tokens),
            dirs: dirs.cloned(),
            downlinks,
            links: Default::default(),
        }
    }

    /// How many files it reads from.
    pub(crate) fn parts(&self) -> usize {
        self.downlinks.len()
    }

    /// The download link of `part`, with the installer's size.
    pub(crate) async fn link(&self, part: usize, renew: bool) -> Result<Link> {
        if !renew && let Some(link) = self.links.lock().await.get(&part) {
            return Ok(link.clone());
        }
        let tokens = {
            let mut tokens = self.tokens.lock().await;
            if let Some(dirs) = &self.dirs
                && tokens.is_expired()
            {
                *tokens = crate::account::fresh(&self.http, dirs, &tokens, false).await?;
            }
            tokens.clone()
        };
        let api = self
            .downlinks
            .get(part)
            .ok_or_else(|| Error::NotFound(format!("installer {part}")))?;
        let link: Downlink = http::json(
            self.http
                .get(http::gog_only(api)?)
                .bearer_auth(tokens.access_token.expose()),
            "asking for a download link",
        )
        .await?;
        // The API's size is rounded; the CDN tells the exact one.
        let first = self.range(&link.downlink, 0, 1, None).await?;
        let size = first
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| Error::Parse {
                context: "asking for a download link",
                detail: "no installer size".into(),
            })?;
        // Where the redirects led; its query, which signs the link, is left out.
        let name = first
            .url()
            .path_segments()
            .and_then(|mut s| s.next_back())
            .unwrap_or_default()
            .to_owned();
        let link = Link {
            url: link.downlink,
            size,
            name,
            checksum: link.checksum.filter(|c| !c.is_empty()),
        };
        self.links.lock().await.insert(part, link.clone());
        Ok(link)
    }

    /// GOG's MD5 sums of `part`'s file, the XML its link names; `None` when it keeps none: no
    /// address, or nothing found there.
    pub(crate) async fn checksum_file(&self, part: usize) -> Result<Option<Vec<u8>>> {
        let Some(url) = self.link(part, false).await?.checksum else {
            return Ok(None);
        };
        // A signed address on GOG's CDN: the account's token does not go with it.
        match http::bytes(self.http.get(url), "reading an installer's checksums").await {
            Ok(xml) => Ok(Some(xml)),
            Err(Error::Http { status: 404, .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Bytes `start..end` of the file at `url`, which is `total` bytes long when known.
    async fn range(
        &self,
        url: &str,
        start: u64,
        end: u64,
        total: Option<u64>,
    ) -> Result<reqwest::Response> {
        let resp = http::send(
            self.http
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={start}-{}", end - 1)),
            "downloading from an installer",
        )
        .await?;
        // A server that ignores the range would send the whole installer.
        if resp.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err(Error::Unsupported(
                "the download server does not serve parts of files".into(),
            ));
        }
        // Nor are other bytes written in their place: another range (a cache), another file (a
        // link renewed after GOG replaced the installer).
        let (from, of) = resp
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("bytes "))
            .and_then(|v| v.split_once('/'))
            .and_then(|(span, of)| Some((span.split_once('-')?.0.parse().ok()?, of.parse().ok())))
            .unzip();
        if from != Some(start) || total.is_some_and(|t| of.flatten() != Some(t)) {
            return Err(Error::Parse {
                context: "downloading from an installer",
                detail: "the server sent other bytes than those asked for".into(),
            });
        }
        Ok(resp)
    }
}

impl Source for GogInstallers {
    async fn size(&self, part: usize) -> Result<u64> {
        Ok(self.link(part, false).await?.size)
    }

    async fn open(
        &self,
        part: usize,
        start: u64,
        end: u64,
    ) -> Result<BoxStream<'static, Result<Vec<u8>>>> {
        let link = self.link(part, false).await?;
        let resp = match self.range(&link.url, start, end, Some(link.size)).await {
            // An expired link.
            Err(Error::Http {
                status: 401 | 403 | 410,
                ..
            }) => {
                let url = self.link(part, true).await?.url;
                self.range(&url, start, end, Some(link.size)).await?
            }
            other => other?,
        };
        Ok(futures::stream::unfold(resp, |mut resp| async move {
            match resp.chunk().await {
                Ok(Some(bytes)) => Some((Ok(bytes.to_vec()), resp)),
                Ok(None) => None,
                Err(e) => Some((
                    Err(Error::network("downloading from an installer", e)),
                    resp,
                )),
            }
        })
        .boxed())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxFile {
    pub path: PathBuf,
    pub entry: ZipEntry,
    /// Index of the installer it comes from.
    pub part: usize,
}

/// What the parts put in the game folder; a DLC's file replaces the game's at the same path.
#[derive(Debug, Default)]
pub struct LinuxSet {
    pub files: Vec<LinuxFile>,
    pub links: Vec<LinuxFile>,
    pub dirs: Vec<PathBuf>,
}

impl LinuxSet {
    pub fn new(parts: &[Part]) -> Result<Self> {
        Self::from_entries(parts.iter().map(|p| p.entries.as_slice()), GAME_DIR)
    }

    /// The files of zips whose entries are under `root` (`read_entries_under`), each one's path
    /// without it.
    pub fn from_entries<'e>(
        parts: impl IntoIterator<Item = &'e [ZipEntry]>,
        root: &str,
    ) -> Result<Self> {
        let mut set = LinuxSet::default();
        let mut index: HashMap<PathBuf, (bool, usize)> = HashMap::new();
        for (part, entries) in parts.into_iter().enumerate() {
            for e in entries {
                let path = safe_relative(e.name.get(root.len()..).unwrap_or_default())?;
                if e.is_dir() {
                    set.dirs.push(path);
                    continue;
                }
                let file = LinuxFile {
                    path: path.clone(),
                    entry: e.clone(),
                    part,
                };
                let link = e.is_symlink();
                match index.get(&path) {
                    Some(&(true, i)) => set.links[i] = file,
                    Some(&(false, i)) => set.files[i] = file,
                    None => {
                        let list = if link { &mut set.links } else { &mut set.files };
                        index.insert(path, (link, list.len()));
                        list.push(file);
                    }
                }
            }
        }
        Ok(set)
    }

    pub fn disk_size(&self) -> u64 {
        self.files.iter().map(|f| f.entry.size).sum()
    }

    /// Where its files and links go.
    pub(crate) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files
            .iter()
            .chain(&self.links)
            .map(|f| f.path.as_path())
    }

    pub fn recorded_files(&self) -> Vec<RecordedFile> {
        self.files
            .iter()
            .chain(&self.links)
            .map(|f| RecordedFile {
                path: f.path.to_string_lossy().into_owned(),
                size: f.entry.size,
                modified: None,
            })
            .collect()
    }
}

pub struct LinuxDownload<'a, S> {
    pub source: &'a S,
    pub cancel: CancellationToken,
    pub progress: &'a (dyn Fn(Progress) + Send + Sync),
    pub free_space: &'a (dyn Fn(&Path) -> Result<u64> + Send + Sync),
}

impl<S: Source> LinuxDownload<'_, S> {
    /// Fills `partial` (keeping verified files from an earlier attempt), then renames it to
    /// `target`. Nothing exists at `target` unless every file was verified. Returns the links
    /// that were left out because they pointed outside the game.
    pub async fn run(&self, set: &LinuxSet, partial: &Path, target: &Path) -> Result<usize> {
        if target.exists() {
            return Err(Error::Refused(format!(
                "{} already exists",
                target.display()
            )));
        }
        crate::paths::ensure_dir(partial)?;
        self.check_space(set, partial)?;
        let (_, skipped) = self
            .fill(set, partial, true, true, None, &nothing_first)
            .await?;
        std::fs::rename(partial, target).map_err(|e| {
            Error::io(
                format!("publish {} as {}", partial.display(), target.display()),
                e,
            )
        })?;
        fsutil::sync_filesystem(target)?;
        Ok(skipped)
    }

    /// Checks a folder Slatty alone writes (a partial one) in place; with `repair`, downloads the
    /// bad files again. An installed game's goes through `check_game`.
    pub async fn check_installed(
        &self,
        set: &LinuxSet,
        dir: &Path,
        repair: bool,
    ) -> Result<Checked> {
        self.check_game(set, dir, repair, None).await
    }

    /// Checks an installed game in place, its right files noted by `keeper`; with `repair`,
    /// downloads the bad ones again, those the person changed copied first.
    pub(crate) async fn check_game(
        &self,
        set: &LinuxSet,
        dir: &Path,
        repair: bool,
        keeper: Option<&Arc<Keeper>>,
    ) -> Result<Checked> {
        if !repair {
            let (checked, _) = self
                .fill(set, dir, false, false, keeper, &nothing_first)
                .await?;
            return Ok(checked);
        }
        if let Some(keeper) = keeper {
            // As in `Download::check_game`: all are readable, and the copies of those surely
            // replaced have room.
            keeper.readable(set.files.iter().map(|f| f.path.clone()).collect())?;
            let there = |f: &LinuxFile| Seen::of_file(&dir.join(&f.path));
            let resized = |f: &&LinuxFile| there(f).is_some_and(|s| s.size != f.entry.size);
            let replaced = set
                .files
                .iter()
                .filter(resized)
                .chain(set.links.iter().filter(|f| there(f).is_some()))
                .map(|f| f.path.clone())
                .collect();
            keeper.ready(replaced, self.needed(set, dir), self.free_space)?;
        }
        self.replace_bad(set, dir, keeper, &nothing_first).await
    }

    /// Checks an installed game in place and downloads its bad files again, calling `begin`
    /// before each file is downloaded, each link changed and each missing folder made. `keeper`
    /// copies the bad files and links the person changed, right before each is replaced.
    pub(crate) async fn replace_bad(
        &self,
        set: &LinuxSet,
        dir: &Path,
        keeper: Option<&Arc<Keeper>>,
        begin: &Begin<'_>,
    ) -> Result<Checked> {
        self.check_space(set, dir)?;
        Ok(self.fill(set, dir, true, false, keeper, begin).await?.0)
    }

    pub(crate) fn check_space(&self, set: &LinuxSet, dir: &Path) -> Result<()> {
        enough("", self.needed(set, dir), (self.free_space)(dir)?)
    }

    /// As `Download::needed`.
    pub(crate) fn needed(&self, set: &LinuxSet, dir: &Path) -> u64 {
        let present: u64 = set
            .files
            .iter()
            .filter_map(|f| {
                std::fs::metadata(dir.join(&f.path))
                    .ok()
                    .filter(|m| m.len() == f.entry.size)
            })
            .map(|m| m.len())
            .sum();
        set.disk_size().saturating_sub(present)
    }

    /// With `download`, `begin` is called before each file is downloaded, each link changed and
    /// each missing folder made. With `resumed`, `dir` is a partial folder: a file synced there is
    /// taken on its size.
    async fn fill(
        &self,
        set: &LinuxSet,
        dir: &Path,
        download: bool,
        resumed: bool,
        keeper: Option<&Arc<Keeper>>,
        begin: &Begin<'_>,
    ) -> Result<(Checked, usize)> {
        let bad = std::sync::Mutex::new(Vec::new());
        let total = Progress {
            files_total: set.files.len(),
            bytes_total: set.disk_size(),
            ..Default::default()
        };
        let files_done = AtomicUsize::new(0);
        let bytes_done = AtomicU64::new(0);
        let network = AtomicU64::new(0);
        let report = |files: usize, bytes: u64| {
            (self.progress)(Progress {
                files_done: files_done.fetch_add(files, Ordering::Relaxed) + files,
                bytes_done: bytes_done.fetch_add(bytes, Ordering::Relaxed) + bytes,
                network_bytes: network.load(Ordering::Relaxed),
                ..total
            })
        };
        report(0, 0);
        let network = &network;
        let first_error: std::sync::Mutex<Option<Error>> = std::sync::Mutex::new(None);
        // On a full disk the other files would fail too, once downloaded; a file of the person's
        // that cannot be copied stops them as well (ADR-0046), and so does `begin`.
        let stopped = AtomicBool::new(false);
        futures::stream::iter(0..set.files.len())
            .for_each_concurrent(FILE_CONCURRENCY, |i| {
                let file = &set.files[i];
                let dest = dir.join(&file.path);
                let (bad, first_error, stopped) = (&bad, &first_error, &stopped);
                async move {
                    if self.cancel.is_cancelled() {
                        first_error.lock().unwrap().get_or_insert(Error::Cancelled);
                        return;
                    }
                    if stopped.load(Ordering::Relaxed) {
                        return;
                    }
                    let result = async {
                        let seen = Seen::of_file(&dest);
                        let verified = (resumed && synced(&dest, file.entry.size)) || {
                            let (dest, entry) = (dest.clone(), file.entry.clone());
                            fsutil::in_background(move || verify_file(&dest, &entry)).await?
                        };
                        if verified {
                            if let Some(keeper) = keeper {
                                keeper.note(&file.path, seen);
                            }
                            report(1, file.entry.size);
                            return Ok(());
                        }
                        bad.lock().unwrap().push(file.path.clone());
                        if download {
                            refuse_outside(dir, &dest)?;
                            // Paused while the file was read: nothing changes for it.
                            if self.cancel.is_cancelled() {
                                return Err(Error::Cancelled);
                            }
                            let begun = begin().await;
                            begun.inspect_err(|_| stopped.store(true, Ordering::Relaxed))?;
                            let tmp = self
                                .download_file(&dest, file, &|n| report(0, n), network)
                                .await?;
                            if let Some(keeper) = keeper {
                                let kept = keeper.keep_in_background(&file.path).await;
                                kept.inspect_err(|_| {
                                    stopped.store(true, Ordering::Relaxed);
                                    let _ = std::fs::remove_file(&tmp);
                                })?;
                            }
                            std::fs::rename(&tmp, &dest)
                                .map_err(|e| Error::io(format!("rename {}", tmp.display()), e))?;
                            if let Some(keeper) = keeper {
                                keeper.note_written(&file.path);
                            }
                        }
                        report(1, if download { 0 } else { file.entry.size });
                        Ok::<(), Error>(())
                    }
                    .await;
                    if let Err(e) = result {
                        if e.is_disk_full() {
                            stopped.store(true, Ordering::Relaxed);
                        }
                        first_error.lock().unwrap().get_or_insert(e);
                    }
                }
            })
            .await;
        if let Some(e) = first_error.into_inner().unwrap() {
            return Err(e);
        }
        let mut skipped = 0;
        for link in &set.links {
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            match self.place_link(dir, link, download, keeper, begin).await? {
                LinkState::Right => {}
                LinkState::Wrong => bad.lock().unwrap().push(link.path.clone()),
                LinkState::Outside => skipped += 1,
                LinkState::Removed => {
                    bad.lock().unwrap().push(link.path.clone());
                    skipped += 1;
                }
            }
        }
        // Checked again once all are made: a link can lead out through another one, whatever its
        // own path says.
        for link in &set.links {
            let dest = dir.join(&link.path);
            let Ok(target) = std::fs::read_link(&dest) else {
                continue;
            };
            if !leads_inside(dir, &dest.parent().unwrap_or(dir).join(&target)) {
                if download {
                    begin().await?;
                    if let Some(keeper) = keeper {
                        keeper.keep_in_background(&link.path).await?;
                    }
                    std::fs::remove_file(&dest)
                        .map_err(|e| Error::io(format!("delete {}", dest.display()), e))?;
                }
                // Not one to repair, unless something of the person's went for it.
                if !keeper.is_some_and(|k| k.has_copied(&link.path)) {
                    bad.lock().unwrap().retain(|p| *p != link.path);
                }
                skipped += 1;
            }
        }
        let mut bad = bad.into_inner().unwrap();
        if download {
            for d in &set.dirs {
                let d = dir.join(d);
                refuse_outside(dir, &d)?;
                if !d.is_dir() {
                    begin().await?;
                }
                crate::paths::ensure_dir(&d)?;
            }
            if !bad.is_empty() {
                fsutil::sync_filesystem(dir)?;
            }
        }
        bad.sort();
        Ok((
            Checked {
                bad,
                reused_bytes: 0,
                copies: keeper.and_then(|k| k.copies()),
            },
            skipped,
        ))
    }

    /// Checks a symbolic link and, with `download`, makes it right, calling `begin` before, what
    /// the person put there copied by `keeper` first. A link out of the game folder is never made.
    async fn place_link(
        &self,
        dir: &Path,
        link: &LinuxFile,
        download: bool,
        keeper: Option<&Arc<Keeper>>,
        begin: &Begin<'_>,
    ) -> Result<LinkState> {
        let raw = self.read_data(link).await?;
        let target = PathBuf::from(String::from_utf8_lossy(&raw).into_owned());
        let dest = dir.join(&link.path);
        if download {
            refuse_outside(dir, &dest)?;
        }
        if !stays_inside(&link.path, &target) {
            // Nor is an older copy of it kept.
            if download && std::fs::read_link(&dest).is_ok() {
                begin().await?;
                if let Some(keeper) = keeper {
                    keeper.keep_in_background(&link.path).await?;
                }
                std::fs::remove_file(&dest)
                    .map_err(|e| Error::io(format!("delete {}", dest.display()), e))?;
                return Ok(LinkState::Removed);
            }
            return Ok(LinkState::Outside);
        }
        let seen = Seen::of(&dest);
        if std::fs::read_link(&dest).is_ok_and(|t| t == target) {
            if let Some(keeper) = keeper {
                keeper.note(&link.path, seen);
            }
            return Ok(LinkState::Right);
        }
        if download {
            begin().await?;
            if let Some(parent) = dest.parent() {
                crate::paths::ensure_dir(parent)?;
            }
            if let Some(keeper) = keeper {
                keeper.keep_in_background(&link.path).await?;
            }
            if std::fs::symlink_metadata(&dest).is_ok_and(|m| !m.is_dir()) {
                std::fs::remove_file(&dest)
                    .map_err(|e| Error::io(format!("replace {}", dest.display()), e))?;
            }
            crate::platform::symlink(&target, &dest)
                .map_err(|e| Error::io(format!("link {}", dest.display()), e))?;
            if let Some(keeper) = keeper {
                keeper.note_written(&link.path);
            }
        }
        Ok(LinkState::Wrong)
    }

    /// Where the local header and data of `file` end at most in its installer.
    async fn end_of(&self, file: &LinuxFile) -> Result<u64> {
        let e = &file.entry;
        Ok((e.header + e.span()).min(self.source.size(file.part).await?))
    }

    /// The whole content of a small entry.
    async fn read_data(&self, file: &LinuxFile) -> Result<Vec<u8>> {
        let e = &file.entry;
        // A link holds a path: a large one is a damaged entry, not read into memory.
        if e.compressed > 1 << 16 || e.size > 1 << 16 {
            return Err(corrupted(&file.path));
        }
        let raw = self
            .source
            .read(file.part, e.header, self.end_of(file).await?)
            .await?;
        let start = zip::local_header_len(&raw)?;
        let data = raw
            .get(start..start + e.compressed as usize)
            .ok_or_else(|| corrupted(&file.path))?;
        let mut out = Vec::new();
        if e.method == zip::DEFLATED {
            flate2::read::DeflateDecoder::new(data)
                .read_to_end(&mut out)
                .map_err(|_| corrupted(&file.path))?;
        } else {
            out = data.to_vec();
        }
        Ok(out)
    }

    /// Writes `file` beside `dest`, ready to be renamed over it, trying again when the connection
    /// fails on the way; returns where. `network` counts the bytes received.
    async fn download_file(
        &self,
        dest: &Path,
        file: &LinuxFile,
        on_bytes: &(dyn Fn(u64) + Sync),
        network: &AtomicU64,
    ) -> Result<PathBuf> {
        if let Some(parent) = dest.parent() {
            crate::paths::ensure_dir(parent)?;
        }
        let tmp = dest.with_file_name(format!(
            "{}{DOWNLOAD_SUFFIX}",
            dest.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default()
        ));
        // Bytes already counted, so a second attempt does not count them again.
        let counted = AtomicU64::new(0);
        let count = |written: u64| {
            let before = counted.fetch_max(written, Ordering::Relaxed);
            if written > before {
                on_bytes(written - before);
            }
        };
        let mut attempt = 0;
        loop {
            let written = match fsutil::restart_staging(&tmp) {
                Ok(out) => self.write_file(out, &tmp, file, &count, network).await,
                Err(e) => Err(e),
            };
            match written {
                Ok(()) => break,
                Err(Error::Cancelled) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(Error::Cancelled);
                }
                Err(e) if attempt < 3 && retry(&e) => {
                    attempt += 1;
                    tracing::debug!("{}: {e}; trying again", file.path.display());
                    tokio::time::sleep(std::time::Duration::from_millis(500 * attempt)).await;
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(e);
                }
            }
        }
        let mode = if file.entry.mode.unwrap_or(0) & 0o111 != 0 {
            0o755
        } else {
            0o644
        };
        let _ = crate::platform::set_mode(&tmp, mode);
        Ok(tmp)
    }

    /// Writes `file` into `out`, the staging file at `tmp`.
    async fn write_file(
        &self,
        out: std::fs::File,
        tmp: &Path,
        file: &LinuxFile,
        count: &(dyn Fn(u64) + Sync),
        network: &AtomicU64,
    ) -> Result<()> {
        let e = &file.entry;
        let sink = Sink {
            out: std::io::BufWriter::with_capacity(BATCH, out),
            crc: flate2::Crc::new(),
            written: 0,
            limit: e.size,
        };
        let mut inflate = Some(if e.method == zip::DEFLATED {
            Inflate::Deflated(flate2::write::DeflateDecoder::new(sink))
        } else if e.method == zip::STORED {
            Inflate::Stored(sink)
        } else {
            return Err(Error::Unsupported(format!(
                "{} is compressed with method {}",
                file.path.display(),
                e.method
            )));
        });
        let end = self.end_of(file).await?;
        // An empty file is stored with no data to fetch.
        let mut body = if e.compressed > 0 {
            Some(self.source.open(file.part, e.header, end).await?)
        } else {
            None
        };
        let mut head: Vec<u8> = Vec::new();
        let mut header_len = None;
        let mut left = e.compressed;
        let mut batch = Vec::with_capacity(BATCH);
        while left > 0 {
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let Some(bytes) = body
                .as_mut()
                .expect("opened when data is left")
                .next()
                .await
            else {
                return Err(closed());
            };
            let mut bytes = &bytes?[..];
            network.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            if header_len.is_none() {
                head.extend_from_slice(bytes);
                if head.len() < 30 {
                    continue;
                }
                let len = zip::local_header_len(&head)?;
                if head.len() < len {
                    continue;
                }
                header_len = Some(len);
                batch.extend_from_slice(&head[len..]);
                bytes = &[];
            }
            batch.extend_from_slice(bytes);
            if batch.len() as u64 > left {
                batch.truncate(left as usize);
            }
            if batch.len() >= BATCH || batch.len() as u64 == left {
                left -= batch.len() as u64;
                let mut i = inflate.take().expect("inflater put back");
                let data = std::mem::take(&mut batch);
                let (back, written) = tokio::task::spawn_blocking(move || {
                    let r = i.write_all(&data).map(|_| i.written());
                    (i, r)
                })
                .await
                .expect("inflate task panicked");
                inflate = Some(back);
                count(written.map_err(|e| write_failed(e, tmp, &file.path))?);
                batch = Vec::with_capacity(BATCH);
            }
        }
        drop(body);
        let sync = synced_on_write(e.size).then(|| tmp.to_path_buf());
        let sink = tokio::task::spawn_blocking(move || {
            let sink = inflate.expect("inflater put back").finish()?;
            if let Some(tmp) = sync {
                fsutil::sync_file(sink.out.get_ref(), &tmp)?;
            }
            Ok(sink)
        })
        .await
        .expect("inflate task panicked")
        .map_err(|e| write_failed(e, tmp, &file.path))?;
        if sink.written != e.size || sink.crc.sum() != e.crc {
            return Err(corrupted(&file.path));
        }
        count(sink.written);
        Ok(())
    }
}

enum LinkState {
    Right,
    /// Missing or another, and made right when downloading.
    Wrong,
    /// It leads out of the game's folder: never made.
    Outside,
    /// It leads out of the game's folder, and one that was there was deleted.
    Removed,
}

/// Whether a link at `path` (relative to the game folder) pointing to `target` stays inside it.
pub(crate) fn stays_inside(path: &Path, target: &Path) -> bool {
    let mut depth = path.components().count() as i64 - 1;
    for c in target.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            Component::RootDir | Component::Prefix(_) => return false,
        }
    }
    true
}

/// The server stopped sending before the end of the range.
fn closed() -> Error {
    Error::io(
        "downloading from an installer",
        std::io::ErrorKind::UnexpectedEof.into(),
    )
}

/// Worth another try: the connection, not the data.
fn retry(e: &Error) -> bool {
    match e {
        Error::Network { .. } => true,
        Error::Io { source, .. } => source.kind() == std::io::ErrorKind::UnexpectedEof,
        Error::Http { status, .. } => *status == 429 || *status >= 500,
        _ => false,
    }
}

fn corrupted(path: &Path) -> Error {
    Error::Refused(format!(
        "{} is corrupted in the installer download",
        path.display()
    ))
}

/// Writing `path` into `tmp` failed: on its data, damaged or larger than the installer says, or
/// on the disk (full, over quota, a network drive gone), which says why.
fn write_failed(e: std::io::Error, tmp: &Path, path: &Path) -> Error {
    match e.kind() {
        // flate2's damaged stream, and the size limit of `Sink`.
        std::io::ErrorKind::InvalidInput | std::io::ErrorKind::InvalidData => corrupted(path),
        _ => Error::io(format!("write {}", tmp.display()), e),
    }
}

/// True when `path` already holds exactly this file.
pub fn verify_file(path: &Path, entry: &ZipEntry) -> Result<bool> {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return Ok(false);
    };
    if !meta.is_file() || meta.len() != entry.size {
        return Ok(false);
    }
    let mut f =
        std::fs::File::open(path).map_err(|e| Error::io(format!("open {}", path.display()), e))?;
    let mut crc = flate2::Crc::new();
    let mut buf = vec![0; BATCH];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| Error::io(format!("read {}", path.display()), e))?;
        if n == 0 {
            break;
        }
        crc.update(&buf[..n]);
    }
    Ok(crc.sum() == entry.crc)
}

/// Where inflated bytes go: the file, and their checksum.
struct Sink {
    out: std::io::BufWriter<std::fs::File>,
    crc: flate2::Crc,
    written: u64,
    /// The size the installer's directory gives: a file inflating past it is stopped there, as
    /// the space check counted that size.
    limit: u64,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written + buf.len() as u64 > self.limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "larger than the installer says",
            ));
        }
        self.out.write_all(buf)?;
        self.crc.update(buf);
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

enum Inflate {
    Stored(Sink),
    Deflated(flate2::write::DeflateDecoder<Sink>),
}

impl Inflate {
    fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self {
            Inflate::Stored(s) => s.write_all(data),
            Inflate::Deflated(d) => d.write_all(data),
        }
    }

    fn written(&self) -> u64 {
        match self {
            Inflate::Stored(s) => s.written,
            Inflate::Deflated(d) => d.get_ref().written,
        }
    }

    fn finish(self) -> std::io::Result<Sink> {
        let mut sink = match self {
            Inflate::Stored(s) => s,
            Inflate::Deflated(d) => d.finish()?,
        };
        sink.flush()?;
        Ok(sink)
    }
}

// Linux builds are installed on Linux alone.
#[cfg(all(test, unix))]
mod tests;
