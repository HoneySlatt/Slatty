use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use clap::Args;
use slatty_core::account::Account;
use slatty_core::installer::Progress;
use slatty_core::maintenance::{self, Change};
use slatty_core::settings;

use crate::{Ctx, shown};

#[derive(Args)]
pub struct UninstallArgs {
    game_id: String,
    /// Also delete the Wine prefix (its `users` folder, where most saves live, is backed up first)
    #[arg(long)]
    delete_prefix: bool,
    /// Do not ask for confirmation
    #[arg(long)]
    yes: bool,
}

#[derive(Args)]
pub struct VerifyArgs {
    game_id: String,
    /// Download again the files that are missing or damaged
    #[arg(long)]
    repair: bool,
}

pub fn uninstall(ctx: &Ctx, args: UninstallArgs) -> Result<()> {
    let install = crate::games::get(ctx, &args.game_id)?;
    println!(
        "Uninstall {} from {}.",
        shown(&install.title),
        shown(install.path.display())
    );
    println!(
        "Only files installed by Slatty and not changed since are deleted; anything else in that \
         folder is kept."
    );
    match (args.delete_prefix, install.runner.prefix()) {
        (true, Some(p)) => println!(
            "The Wine prefix {} is deleted after its saves (users folder, registry, ProgramData) \
             are backed up.",
            p.display()
        ),
        (false, Some(p)) => println!("The Wine prefix {} (local saves) is kept.", p.display()),
        _ => {}
    }
    if !args.yes && !crate::confirm("Proceed?")? {
        println!("Cancelled.");
        return Ok(());
    }
    let r = maintenance::uninstall(&ctx.db, &ctx.dirs, &args.game_id, args.delete_prefix)?;
    println!("{} file(s) removed.", r.removed_files);
    if !r.kept.is_empty() {
        println!(
            "Kept in {} (not installed by Slatty, or changed since):",
            install.path.display()
        );
        // Named by the game, which writes its folder.
        for k in &r.kept {
            println!("  {}", shown(k.display()));
        }
    }
    if let Some(b) = &r.prefix_backup {
        println!("Prefix saves backed up to {}", b.display());
    }
    Ok(())
}

pub async fn verify(ctx: &Ctx, args: VerifyArgs) -> Result<()> {
    let cancel = crate::cancelled_by_ctrl_c();
    let last = Mutex::new(None::<Instant>);
    let progress = |p: Progress| {
        let mut last = last.lock().unwrap();
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
            || p.files_done == p.files_total
        {
            *last = Some(Instant::now());
            println!("  files {}/{}", p.files_done, p.files_total);
        }
    };
    // An Epic game needs no GOG account.
    let checked = if slatty_core::store::epic_app(&args.game_id).is_some() {
        slatty_core::epic::install::check(
            &ctx.db,
            &ctx.dirs,
            &ctx.http,
            &args.game_id,
            args.repair,
            &progress,
            cancel,
        )
        .await
    } else {
        let mut account = Account::load(&ctx.db, &ctx.dirs).await?;
        let tokens = account.tokens(&ctx.http).await?.clone();
        maintenance::check(
            &ctx.db,
            &ctx.dirs,
            &ctx.http,
            &tokens,
            &args.game_id,
            args.repair,
            &progress,
            cancel,
        )
        .await
    };
    let checked = checked.inspect_err(|e| print_copies(e.copies()))?;
    let bad = checked.bad;
    if bad.is_empty() {
        println!("All files are intact.");
    } else {
        println!(
            "{} file(s) {}:",
            bad.len(),
            if args.repair {
                "repaired"
            } else {
                "missing or damaged"
            }
        );
        for b in &bad {
            println!("  {}", shown(b.display()));
        }
        if !args.repair {
            println!("Run with --repair to download them again.");
        }
        if checked.reused_bytes > 0 {
            println!(
                "{} of intact data copied from the damaged files instead of downloaded.",
                crate::install::size(checked.reused_bytes)
            );
        }
        print_copies(checked.copies.as_ref());
        // A script that checks a game learns of it from the exit status too.
        if !args.repair {
            anyhow::bail!("files are missing or damaged");
        }
    }
    Ok(())
}

/// Tells where the files the person may have changed or added went, before an operation replaced
/// them.
pub(crate) fn print_copies(copies: Option<&slatty_core::installer::Copies>) {
    if let Some(copies) = copies {
        println!(
            "{} file(s) you may have changed or added were copied first to {}:",
            copies.files.len(),
            shown(copies.folder.display())
        );
        for f in &copies.files {
            println!("  {}", shown(f.display()));
        }
    }
}

#[derive(Args)]
pub struct UpdateArgs {
    /// Game to update; without it, every game installed by Slatty is checked
    game_id: Option<String>,
    /// Only report whether an update is available
    #[arg(long)]
    check: bool,
    /// Turn automatic updates on or off (the interface applies them; on until turned off). A
    /// game on an older build chosen by hand is never updated without asking.
    #[arg(long, value_name = "on|off", conflicts_with_all = ["game_id", "check"])]
    automatic: Option<OnOff>,
}

#[derive(Clone, Copy, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

pub async fn update(ctx: &Ctx, args: UpdateArgs) -> Result<()> {
    if let Some(state) = args.automatic {
        let on = matches!(state, OnOff::On);
        settings::set_auto_update(&ctx.db, on)?;
        println!("Automatic updates are {}", if on { "on" } else { "off" });
        return Ok(());
    }
    // An Epic game's builds are asked of Epic, without any GOG account.
    let epic = |id: &str| slatty_core::store::epic_app(id).is_some();
    let Some(game_id) = args.game_id else {
        let gog = gog_tokens(ctx).await;
        for install in slatty_core::install::Install::list(&ctx.db)? {
            let check = if epic(&install.game_id) {
                slatty_core::epic::install::check_update(
                    &ctx.db,
                    &ctx.dirs,
                    &ctx.http,
                    &install.game_id,
                )
                .await
            } else {
                match &gog {
                    Ok(tokens) => {
                        maintenance::check_update(
                            &ctx.db,
                            &ctx.dirs,
                            &ctx.http,
                            tokens,
                            &install.game_id,
                        )
                        .await
                    }
                    Err(e) => {
                        println!(
                            "{:>12}  {:<40} error: {e}",
                            install.game_id,
                            shown(&install.title)
                        );
                        continue;
                    }
                }
            };
            match check {
                Ok(Some(u)) => println!(
                    "{:>12}  {:<40} {} -> {}{}",
                    install.game_id,
                    shown(&install.title),
                    u.installed_version,
                    u.available_version,
                    if settings::held_back(&ctx.db, &install.game_id)? {
                        "  (older build chosen: updated only when asked)"
                    } else {
                        ""
                    }
                ),
                Ok(None) => println!(
                    "{:>12}  {:<40} up to date",
                    install.game_id,
                    shown(&install.title)
                ),
                Err(slatty_core::Error::Refused(_)) => {
                    println!(
                        "{:>12}  {:<40} not installed by Slatty",
                        install.game_id,
                        shown(&install.title)
                    )
                }
                Err(e) => println!(
                    "{:>12}  {:<40} error: {e}",
                    install.game_id,
                    shown(&install.title)
                ),
            }
        }
        return Ok(());
    };
    let tokens = match epic(&game_id) {
        true => None,
        false => Some(gog_tokens(ctx).await?),
    };
    if args.check {
        let check = match &tokens {
            Some(tokens) => {
                maintenance::check_update(&ctx.db, &ctx.dirs, &ctx.http, tokens, &game_id).await?
            }
            None => {
                slatty_core::epic::install::check_update(&ctx.db, &ctx.dirs, &ctx.http, &game_id)
                    .await?
            }
        };
        match check {
            Some(u) => println!(
                "Update available: {} -> {}",
                u.installed_version, u.available_version
            ),
            None => println!("Up to date."),
        }
        return Ok(());
    }
    apply_change(ctx, tokens.as_ref(), &game_id, Change::Update).await
}

async fn gog_tokens(ctx: &Ctx) -> Result<slatty_core::auth::Tokens> {
    let mut account = Account::load(&ctx.db, &ctx.dirs).await?;
    Ok(account.tokens(&ctx.http).await?.clone())
}

/// Applies `change` to a GOG game with `tokens`; without them, updates an Epic game.
async fn apply_change(
    ctx: &Ctx,
    tokens: Option<&slatty_core::auth::Tokens>,
    game_id: &str,
    change: Change,
) -> Result<()> {
    let cancel = crate::cancelled_by_ctrl_c();
    let last = Mutex::new(None::<Instant>);
    let progress = |p: Progress| {
        let mut last = last.lock().unwrap();
        if last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
            || p.files_done == p.files_total
        {
            *last = Some(Instant::now());
            println!("  files {}/{}", p.files_done, p.files_total);
        }
    };
    let result = match tokens {
        Some(tokens) => {
            maintenance::reconfigure(
                &ctx.db, &ctx.dirs, &ctx.http, tokens, game_id, change, &progress, cancel,
            )
            .await
        }
        None => {
            slatty_core::epic::install::update(
                &ctx.db, &ctx.dirs, &ctx.http, game_id, &progress, cancel,
            )
            .await
        }
    };
    match result {
        Ok(r) => {
            // An Epic game's goes to the newest build whatever it started with.
            if r.resumed && tokens.is_some() {
                println!(
                    "An unfinished change was completed first; run the command again for the new one."
                );
            } else if r.resumed {
                println!("An unfinished update was completed.");
            }
            println!("Now at {} (was {}).", r.to_version, r.from_version);
            println!(
                "{} file(s) downloaded, {} removed.",
                r.downloaded.len(),
                r.removed.len()
            );
            if !r.patched.is_empty() {
                println!(
                    "{} file(s) rebuilt from GOG's binary patches ({} downloaded).",
                    r.patched.len(),
                    crate::install::size(r.patch_bytes)
                );
            }
            if r.reused_bytes > 0 {
                println!(
                    "{} of unchanged data copied from the installed files instead of downloaded.",
                    crate::install::size(r.reused_bytes)
                );
            }
            print_copies(r.copies.as_ref());
            Ok(())
        }
        Err(e) => {
            print_copies(e.copies());
            if !matches!(e.cause(), slatty_core::Error::Cancelled) {
                return Err(e.into());
            }
            if maintenance::update_pending(&ctx.db, game_id)?.is_some() {
                println!("Paused. The game cannot be launched until the same command completes.");
            } else {
                println!("Stopped before any file of the game was changed.");
            }
            Ok(())
        }
    }
}

#[derive(Args)]
pub struct ContentArgs {
    game_id: String,
    /// Switch the game to this language (as listed without options)
    #[arg(long, conflicts_with_all = ["add_dlc", "remove_dlc"])]
    language: Option<String>,
    /// Install these owned DLC
    #[arg(long, num_args = 1.., value_name = "DLC_ID")]
    add_dlc: Vec<String>,
    /// Remove these DLC
    #[arg(long, num_args = 1.., value_name = "DLC_ID")]
    remove_dlc: Vec<String>,
}

pub async fn content(ctx: &Ctx, args: ContentArgs) -> Result<()> {
    if slatty_core::store::epic_app(&args.game_id).is_some() {
        bail!(
            "Epic installs every file of its newest build: there is no language or DLC to choose"
        );
    }
    let mut account = Account::load(&ctx.db, &ctx.dirs).await?;
    let tokens = account.tokens(&ctx.http).await?.clone();
    if let Some(language) = args.language {
        return apply_change(
            ctx,
            Some(&tokens),
            &args.game_id,
            Change::Language(language),
        )
        .await;
    }
    if !args.add_dlc.is_empty() || !args.remove_dlc.is_empty() {
        let record = slatty_core::installer::InstallRecord::load(&ctx.dirs, &args.game_id)?
            .ok_or_else(|| anyhow::anyhow!("{} was not installed by Slatty", args.game_id))?;
        let mut dlcs: Vec<String> = record
            .dlcs
            .into_iter()
            .filter(|d| !args.remove_dlc.contains(d))
            .collect();
        for d in args.add_dlc {
            if !dlcs.contains(&d) {
                dlcs.push(d);
            }
        }
        return apply_change(ctx, Some(&tokens), &args.game_id, Change::Dlcs(dlcs)).await;
    }
    let plan =
        maintenance::content_options(&ctx.db, &ctx.dirs, &ctx.http, &tokens, &args.game_id).await?;
    println!(
        "{} — version {}",
        shown(&plan.title),
        shown(&plan.build.version_name)
    );
    crate::install::print_language(&plan);
    crate::install::print_dlcs(&plan.dlcs);
    Ok(())
}

#[derive(Args)]
pub struct SetupArgs {
    game_id: String,
    /// Show what would be downloaded and run, without doing it
    #[arg(long)]
    dry_run: bool,
    /// Run again even if it already ran for the installed build
    #[arg(long)]
    force: bool,
}

pub async fn setup(ctx: &Ctx, args: SetupArgs) -> Result<()> {
    let install = crate::games::get(ctx, &args.game_id)?;
    let mut account = Account::load(&ctx.db, &ctx.dirs).await?;
    let tokens = account.tokens(&ctx.http).await?.clone();
    if args.dry_run {
        let preview = slatty_core::setup::preview(&ctx.dirs, &ctx.http, &tokens, &install).await?;
        for d in &preview.dependencies {
            println!("download: {} ({})", d.readable_name, d.executable.path);
        }
        for c in &preview.commands {
            println!(
                "run: {}\n  {} {}",
                c.label,
                c.program.display(),
                c.args.join(" ")
            );
        }
        if preview.commands.is_empty() {
            println!("Nothing to run for this game.");
        }
        return Ok(());
    }
    if install
        .runner
        .prefix()
        .is_some_and(|p| !p.join("drive_c/users").is_dir())
    {
        anyhow::bail!(
            "the Wine prefix does not exist yet; launch the game once (the setup then runs automatically)"
        );
    }
    let unfinished = std::sync::atomic::AtomicBool::new(false);
    let emit = |e: slatty_core::setup::SetupEvent| match e {
        slatty_core::setup::SetupEvent::Downloading => println!("Downloading setup files…"),
        slatty_core::setup::SetupEvent::Running(label) => println!("Running {label}…"),
        slatty_core::setup::SetupEvent::NonZeroExit { label, code } => println!(
            "  {label} exited with {}",
            slatty_core::session::exit_code(code)
        ),
        slatty_core::setup::SetupEvent::Unfinished { again } => {
            unfinished.store(true, std::sync::atomic::Ordering::Relaxed);
            if again {
                println!("A step failed: the setup runs again at the game's next launch.")
            } else {
                println!(
                    "A step failed again: the setup is left as it is; `--force` runs it again."
                )
            }
        }
    };
    // As before a launch: a runtime umu lacks is installed now, outside the sandbox.
    if install.isolated {
        slatty_core::runner::refresh_runtimes(
            &ctx.db,
            &ctx.dirs,
            slatty_core::runner::container(&install),
        )
        .await;
    }
    // Asking for the setup is agreeing to it.
    if cfg!(windows) {
        println!("Windows may ask for administrator rights for GOG's setup.");
    }
    let ran = slatty_core::setup::run(
        &ctx.dirs,
        &ctx.http,
        &tokens,
        &install,
        &slatty_core::session::supervisor_exe(),
        args.force,
        &emit,
    )
    .await?;
    if unfinished.into_inner() {
        anyhow::bail!("the setup did not finish");
    }
    if ran.is_empty() {
        println!("Setup already done for the installed build (use --force to run it again).");
    } else {
        println!("Setup done ({} step(s)).", ran.len());
    }
    Ok(())
}
