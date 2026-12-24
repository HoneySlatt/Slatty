# Architecture

This page is for people reading or changing the code. [AGENTS.md](../AGENTS.md) lists the rules
the code depends on; [SECURITY.md](../SECURITY.md) the protections, from the user's side.

## Overview

```
 slatty-gui (Iced) ─┐                  ┌─ GOG: sign-in, library, content system and CDN,
 slatty (CLI) ──────┼──> slatty-core ──┤        cloud storage, achievements, play time
                    │                  ├─ the Steam client's files (read only), steam:// addresses
 session supervisor ┘                  ├─ umu-launcher → pressure-vessel (in bubblewrap) → Proton
 (/proc/self/exe)                      ├─ steam-run, for native games on NixOS
                                       ├─ Comet and its Galaxy service, beside a game
                                       ├─ GitHub (Proton builds), SteamGridDB, umu's database
                                       └─ disk: keyring, state.db, data, cache, state, config
```

```
crates/core     slatty-core     every behaviour; no interface code
crates/cli      slatty          command line, diagnostics; tests that spawn real processes
crates/app      slatty-app      the interface's state, messages, update and background work, free of Iced
crates/gui      slatty-gui      Iced interface: views, styles, what Iced runs for the state
crates/measure  slatty-measure  measures the interface at 10,000 games on a fake profile; Linux only, not packaged
```

The core has no interface dependency and is tested on its own. Both front ends call the same core
functions. Long operations take a `CancellationToken` and report progress through a callback or
typed events (`PlayEvent`, `InstallEvent`, `Progress`); the core returns typed errors
(`error::Error`), and the words the user reads are chosen by the front ends. Either binary can
become the session supervisor (see [Game sessions](#game-sessions)).

## Core modules

**Accounts and network**

| Module | Responsibility |
|---|---|
| `auth` | Sign-in address, code exchange, token refresh, game-scoped tokens |
| `account` | The active account; refresh under a lock shared by every process; avatar |
| `credentials` | GOG and Epic tokens, SteamGridDB and Steam Web API keys: in the system keyring (Secret Service), or in 0600 files under `<data>/secrets` once that folder exists, the person's choice ([ADR-0040](adr/0040-secrets-in-files-when-chosen.md)) |
| `secret` | `Secret`, whose `Debug` hides its value |
| `http` | The shared client; reads retried on transient failures; errors stripped of their address; `gog_only` for addresses a GOG answer names |

**Library**

| Module | Responsibility |
|---|---|
| `library` | GOG's library and gamesdb metadata, cached per account; covers, key art and images; whether a product can be installed |
| `overview` | Per game: achievement counts, cloud save support and play time, cached per account |
| `custom` | Titles, sorting titles, covers, backgrounds and hidden games the user chose, apart from GOG's data |
| `steamgriddb` | SteamGridDB search, grids, heroes and icons, once turned on |
| `store` | Which store a game id belongs to: GOG's product id, `steam-<app id>`, `epic-<app name>`, `local-<number>`, `emu-<number>` |
| `steam` | Steam's games, read from the client's files: `local`, `appinfo`, `vdf`, `stats`, `running`, `library`, `client`, `web` (see [Steam games](#steam-games)) |
| `epic` | The Epic Games Store: `auth` (sign-in, tokens refreshed under a lock), `library` (the account's games and their covers, cached), `manifest` and `chunk` (Epic's build formats), `download` (writing a build from its chunks), `install` (a game's newest build, installed and registered), `launch` (its program, and its sign-in for a launch), `cloud` (its cloud saves: Epic's snapshots as a `cloud::transport::CloudTransport`), `achievements` (a game's achievements and the account's progress, from Epic's GraphQL API, behind the `Graphql` trait) (see [Epic games](#epic-games)) |
| `added` | Games added by hand (see [Games added by hand](#games-added-by-hand)) |
| `emulated` | Games run in an emulator (see [Emulated games](#emulated-games)) |

**Installing and looking after games**

| Module | Responsibility |
|---|---|
| `galaxy` | GOG's content system: builds, build metadata, depot manifests, secure links, chunks from the fastest CDN endpoint (`galaxy::speeds`) |
| `installer` | Install plans (`plan`), staged and verified downloads (`download`), resumable jobs (`job`), install records (`record`), the files the person changed told and copied (`keeper`); `installer::linux` and `installer::zip` read Linux builds from GOG's offline installers |
| `offline` | GOG's offline installers downloaded whole to keep: the offer by system and language, resumable jobs, downloads checked against GOG's MD5 sums, files already in the folder too (those a job checked itself noted in it, by inode, size, modification and change times) |
| `patches` | GOG's binary patches between builds: lookup, delta download, xdelta3 |
| `install` | Installed games: their record in the database, Proton build, isolation; imports from a folder or from Heroic |
| `maintenance` | Verify, repair, uninstall, updates and content changes (`reconfigure`) |
| `setup` | GOG's post-install setup: install scripts, setup programs, redistributables |
| `gameinfo` | A game's `goggame-<id>.info`; Windows paths resolved case-insensitively |
| `units` | Sizes and speeds as shown (decimal units, megabits a second) |

**Running games**

| Module | Responsibility |
|---|---|
| `runner` | Launch commands for umu and Proton, Wine and native games; prefix creation; isolation |
| `environment` | Validation, storage and precedence of launch variables |
| `umu` | A game's id in umu's database, so umu applies its fixes |
| `session` | The session supervisor (a subreaper on Linux, a job object on Windows: `session::windows`), session records, play time |
| `play` | The whole play flow (see [Play](#play)) |
| `playtime` | Play time read from GOG, sessions reported to GOG |
| `logs` | Logs of the programs the launcher starts, the last run and the two before |
| `protons` | Proton builds downloaded from GitHub (see [Proton builds](#proton-builds)) |

**Saves and achievements**

| Module | Responsibility |
|---|---|
| `cloud` | Save locations (`locations`), local scan (`scan`), three-way plan (`plan`), transport (`transport`), the sync itself (`sync`), diagnostics (`inspect`) |
| `achievements` | Achievement lists, manual unlock and clear |
| `comet` | Comet, supervised beside a game; `comet::Unlocks` reads what it records |
| `galaxy_service` | Comet's dummy `GalaxyCommunication` service, registered in a game's prefix |

**Foundations**

| Module | Responsibility |
|---|---|
| `db` | SQLite state database; versioned migrations, only ever appended |
| `settings` | Every setting, a key/value row with a getter and a setter |
| `stored` | The format of the files Slatty keeps: whether this build may read one, and rewrite it |
| `paths` | Data folders (`Dirs`), game id checks |
| `fsutil` | Staged writes, file reads of bounded size, work at the lowest priority (`in_background`) |
| `platform` | The file and process calls that differ between Linux and Windows, made the same way everywhere else |
| `lock` | One operation per game, one interface at a time |
| `error` | Typed errors |
| `doctor` | Checks of the system (`slatty doctor`) and the sandbox check before an isolated launch |

## Command line

`crates/cli/src/main.rs` declares the commands with clap and dispatches them; each group has its
module: `auth`, `library`, `install`, `games` (import, forget, isolation, launch-spec, installs),
`added` (add, remove), `maintenance` (uninstall, verify, update, content, setup), `launch`,
`cloud`, `achievements`, `proton`, `steam`. Its tests (`crates/cli/tests`) start real processes:
the supervisor with detached children, fake games, a fake Steam installation; those that need real
Proton, umu or Comet are ignored by default ([testing](testing.md)).

## Interface

The interface follows Iced's state, message, update and view split, in two crates:

- `slatty-app` (`crates/app`) is the state: `App`, the `Message` enum and navigation in `lib.rs`
  (`update` only dispatches), each feature's state, messages and background tasks in a module of
  its own. It names no Iced type: its tasks, what it listens to, sizes, pictures, colours and keys
  are its own, so another interface framework could draw the same state;
- `slatty-gui` (`crates/gui`) draws it with Iced: `main.rs` starts Iced with an `App` that wraps
  the state and dereferences to it; views live under `ui/`, one module per page or panel, as
  `impl App` blocks; `run` hands the state's tasks and subscriptions to Iced, `theme` its look,
  applied as saved (`look::apply_saved`) before the first frame. `probe`, built only with the
  `probe` feature, wraps `update` and `view` and listens to frames, to write the log
  `slatty-measure` reads and to scroll and open pages by itself
  ([testing.md](testing.md#the-probe)).

The modules below are the state's (`crates/app/src`) unless named under `ui/`, `run`, `theme`,
`icons` or `graphics` (`crates/gui/src`).

| Module | Responsibility |
|---|---|
| `boot` | What the first page needs, read on a thread begun as the program starts (see [Start-up](#start-up)) |
| `graphics` | The graphics backends the window starts with |
| `login` | Sign-in, sign-out, avatar; work tied to the account signed in (`account_task`) |
| `library` | Library sync, covers and images, shelves, sort and filters, kept lists and sort keys |
| `sidebar` | The list of every game beside the library: open or closed and its width (kept in the settings, the width dragged through a subscription to the pointer while its edge is held), its search, its rows in view, and the icons of those alone asked for after every message: the one chosen in Edit game, else the store's, else a GOG game's Steam twin's, each one that cannot be read or is not about square giving way to the next |
| `scaled` | Covers, key art and icons drawn from copies made at the size they are shown |
| `install`, `downloads` | The Install drawer, the download, the queue |
| `offline` | Offline installers: their drawer's choices, their download through the queue (entries `installers:<id>`) |
| `maintenance`, `updates` | Verify, repair, uninstall, content changes; automatic updates |
| `play`, `cloud`, `achievements` | A game session, cloud saves, achievements |
| `steam` | Steam's games beside GOG's |
| `epic` | Epic's games beside GOG's: signing in from Settings → Account, the library read at start |
| `add`, `edit` | Adding a game by hand or an emulated one; editing a game's title and images |
| `runners`, `emulators`, `settings` | Settings → Runners; Settings → Emulators and its scan; the rest of Settings |
| `environment`, `ui/environment` | The shared editor for launch defaults and game overrides |
| `couch`, `pad` | The couch mode: where its focus is, its moves, its lists (home rows, its library, its downloads); gamepads read through gilrs on a thread of their own, a held direction repeating, and its keys (see [Couch mode](#couch-mode)) |
| `notify` | Cards in the window, each sliding in, desktop notifications |
| `motion` | Covers answering the pointer or the couch mode's focus (shown by degrees, going back once left), drawers and dialogs coming into place, each by its layer, the couch mode's Home fading its key art into the next; frames drawn only while one moves |
| `work` | Shared helpers for background work: GOG tokens, throttled progress |
| `format` | Text shown to the user: sizes, durations, dates, what a session or a cloud sync did |
| `task` | Slatty's own `Task`: background work and what it asks of the window (scroll, focus, clipboard, full screen, where a part of the page is), working as Iced's, so that the state does not depend on the interface framework |
| `listen` | What the interface listens to after each message (frames, timers, keys, the window, gamepads, the pointer), as a list of Slatty's own |
| `run` | What Iced runs for the state: its tasks and their requests to the window, what it listens to, and the messages read from Iced's events (keys, the window, the pointer) |
| `look`, `presets` | The look as the state keeps it: design tokens read from the theme file, the built-in themes, the font family chosen |
| `theme`, `icons` | The tokens in Iced's colours, made again when the look changes; widget styles; the fonts as Iced draws them; Lucide icons |
| `ui/*` | The views: top bar and layers (`mod`), building blocks (`widgets`), pages (`library`, `game`, `achievements`, `settings`, `downloads`), the list of games beside the library (`sidebar`), drawers and dialogs (`install`, `installers`, `game_settings`, `manage`, `cloud`, `edit`, `add`, `panels`), the couch mode's pages and layers (`couch`), `even_grid`, `pointer`, `slide` (a drawer or a notification card moved without being narrowed) |

`slatty-gui` re-exports the state's modules under the paths the views and tests use
(`crate::install::…`).

Each feature keeps its state, messages and background tasks in its module:

- `add`, `couch`, `downloads`, `edit`, `emulators`, `environment`, `epic`, `install`, `maintenance`, `notify`,
  `offline`, `runners`, `settings`, `sidebar`, `steam` and `updates` have a message enum of their
  own and an `impl App { fn update_<feature>(…) }` block;
- `play` has `PlayMsg` and `on_play`;
- `library`, `cloud`, `achievements` and `scaled` handle `Message` variants through methods of
  `App`;
- the couch mode starts its work through the desktop window's messages: a new action there sends
  the desktop's message rather than doing the work again.

Nothing slow runs on the interface thread. Background work goes through `Task::perform`, file and
processor work through `tokio::task::spawn_blocking`, and progress through
`work::progress_stream`, throttled to four updates a second.

Views never name a colour: every colour, radius and motion comes from `theme::tokens()`, a built-in
theme (`presets`) with `~/.config/slatty/theme.toml` over it ([theming](theming.md)).

Icons are Lucide SVGs in `crates/gui/assets/icons`, named in the `Icon` enum, which gives each its
file (`crates/app/src/icons.rs`).

Dialogs and menus are layers over the page, each over an empty layer, and the notice banner keeps
its place: the page stays the same widget whatever opens over it, so Iced keeps its state (the
library's scroll position). The empty layer comes first because an Iced `stack` takes the size of
its first layer: it fills the window.

### Start-up

The window and the graphics driver take about 100 ms to set up. `boot::start` reads what the first
page needs meanwhile, on a thread begun as the program starts: the database, the account, the
library cache, settings. It reads nothing from game folders or Steam libraries, which can sit on a
network drive taking seconds to wake up, nor from the keyring, whose prompt would hold it: how
each game starts, the Proton builds found there, and whether keys are saved are read once the
library shows. The system's fonts are read on another thread begun at the same time.

`main` reads the theme, the font and the graphics backend before the first frame, so the window
never shows another look first. One interface runs at a time: `boot` takes
`locks/interface.lock`, and a second window says Slatty is already open. The command line
still runs beside it.

`graphics` chooses the backends: Iced has wgpu start every backend and pick the best adapter. Where
that is a Vulkan GPU anyway (not drawn by the processor), the next starts set `WGPU_BACKEND=vulkan`
before any thread runs (`settings::vulkan_only`), which shows the library sooner and takes less
memory. Five seconds after each start, `boot`'s thread checks that the backend still finds an
adapter; one that stopped working costs one start drawn in software, then every backend is started
again. A `WGPU_BACKEND` the user set is left alone.

### Work for an account

Work started for the signed-in account (`App::account_task`) carries the sign-in it began in, and
its result is dropped once that sign-in has ended: a late answer never fills the page of the next
account, nor that of the same account signed in again. For an account forgotten since
(`App::forgotten`), what that work wrote into the account's cache as it ended is deleted again
(`App::forget_again`). Such work, and a game session's cloud, achievement and play time steps,
load credentials with `Account::load_for`, which refuses when another account is now signed in.

### Staying fluid at 10,000 games

- **Only the rows in view are built.** The cover grid and the Achievements grid build the rows in
  view and one row of margin (`library::GridWindow`), with one child per row of the whole grid
  (`ui::widgets::grid_rows`), a space of the same height when out of view: a row still in view
  after a scroll is the same child, and Iced keeps what it laid out for it (titles in scripts the
  font lacks are slow to shape).
- **Lists are kept.** The games each tab lists (`library::Lists`) are kept until a message that
  can change them; those that cannot (scroll steps, frames, covers, progress…) are in
  `Message::keeps_lists`. A new message that comes many times a second, or with the others just
  after start, and changes no list belongs there. One that changes what a list shows must not be
  there, or must clear the lists itself when it does (`App::playtimes_fetched`, only when sorted
  by play time). Sort keys are made once per title (`library::SortKeys`), at start off the
  interface thread.
- **Images come from files.** Covers and images are cached as files named after their format and
  shown with `image::Handle::from_path`: the interface holds no image bytes. At start the covers
  already cached are found in one pass over their folder and shown in one message.
- **Images are drawn at their size.** Iced draws an image larger than its place by sampling four of
  its pixels, without smaller copies to read from, and enlarges a smaller one by blending, softly.
  `scaled` makes each cover once at the card's width in pixels (the card's width times the
  window's scale), with Lanczos3, at the lowest priority, four at a time, those in view first, in
  `scaled/<width>/` of the cover's cache; copies of the size before stay, for a window moved
  between screens. The key art of the game page, and of the couch mode's Home once its focus rests
  on a game, is made at the window's width rounded up to 1920, 2560 or 3840 pixels; narrower art is enlarged with Lanczos3 and sharpened with AMD's RCAS (FSR 1),
  up to a 4K screen's pixels. On a large screen the couch mode draws its covers wider than the
  grid's copies and GOG's covers: those in view are enlarged the same way at the size drawn
  (`App::scale_couch_covers`), beside the key art. Key art copies take at most 2 GiB, those shown
  longest ago going first, never one shown in this session. Copies of GOG's images go into the
  account's cache, so they go with it. The grid draws covers through `App::grid_cover`, the game
  page its key art through `App::shown_art`, and covers drawn larger than the grid's (the couch
  mode's) through `App::cover_at`: each gives the copy once it exists. A new place showing a cover
  or key art goes through them too.

`library_at_10000_games` (an ignored test) measures the views; [testing](testing.md) says how the
application itself is measured, and [measurements](measurements.md) what it found.

## Rules every part follows

- **Game ids.** A game id names files (locks, records, prefixes, covers), so it is checked before
  any path is built from it. `store::of` accepts GOG's product id, `steam-<app id>`,
  `epic-<app name>`, `local-<number>` and `emu-<number>`, and refuses anything unsafe in a file
  name. `paths::check_owned_id` accepts all but Steam's, and guards whatever installs, records or
  deletes a game's files: a Steam game's files, which Steam owns, never are. `paths::check_game_id` accepts GOG's alone and
  guards every request to GOG about a game, so GOG never learns of the others.
- **One operation per game.** Installing, discarding an install, verifying or repairing, updating
  or changing content, uninstalling, syncing cloud saves (checking does not), running setup and
  playing each hold `locks/game-<id>.lock`. A second one on the same game, from the same process
  or another (command line and interface), is refused rather than touch files in use. A game
  started from Slatty keeps it busy until its last process ends, even once the launcher
  closed or crashed: the session supervisor holds `session-<id>.lock` while it runs.
- **Staged writes.** Files are written under a temporary name, then renamed
  (`fsutil::write_atomic`, `temp_sibling`). A game folder appears only once every file is
  verified. Nothing is written through a symbolic link that leads out of the game folder
  (`installer::refuse_outside`, `leads_inside`), and every path from GOG goes through
  `installer::safe_relative`.
- **Destructive actions refuse or keep a copy.** Only files Slatty installed (its install
  record) are ever deleted from a game folder. One the person changed since is copied before a
  repair or an update replaces or deletes it (`installer::keeper`), and left by an uninstall
  ([ADR-0046](adr/0046-game-files-the-person-changed.md)). Saves are copied before they are
  replaced.
- **Network behind traits.** `galaxy::ContentSource`, `cloud::CloudTransport` and
  `installer::linux::Source` have in-memory fakes with fault injection, so tests need no network.
  Read-only requests go through `http::json` and `http::bytes`, which retry transient failures.
- **Settings** are key/value rows, each with a constant key, a getter defaulting sensibly when the
  row is missing and a setter in `settings.rs`. The database changes only by appending a migration
  to `db::MIGRATIONS`.
- **Stored formats** ([ADR-0045](adr/0045-how-stored-formats-evolve.md)). A file Slatty keeps and
  cannot fetch again says its `format`, 1 when absent; a newer one, when its `readable_from` allows,
  is read and never rewritten by an older build, and otherwise shown as unreadable and kept. One
  entry a build cannot read never hides the others, and a field may always be missing, written by
  an older build. A change of what a column means, or a new kind of runner, platform or emulator,
  comes with a migration, which an older build refuses. Built file by file with each one's first
  change: today the install record alone says its format; `stored::access` reads it, and Epic's
  install file is checked too. `installer::check_writable` guards whatever would change a game's
  record. The rest is [debt](debt.md).

## Main flows

### Sign-in

GOG accepts only its Galaxy client's redirect address (`https://embed.gog.com/on_login_success`).

1. The system browser opens GOG's sign-in page.
2. The user pastes the address they land on; Slatty takes the code from it.
3. The code is exchanged for tokens, which go to the keyring.

Refreshes take a file lock, so the command line and the interface never refresh at once; GOG does
not rotate the refresh token. A download that outlasts the access token (about an hour) renews it
the same way before asking for new links.

### Library and overview

`library` reads the account's products from `galaxy-library.gog.com`, then each game's metadata
and images from gamesdb, and caches them per account; a game gamesdb fails to describe during a
sync keeps what an earlier sync got. In the background, `overview` asks, for the games not read
yet, whether they have achievements and cloud saves (through a token for the game, as Galaxy does)
and their play time, and keeps the answers; the Achievements tab's **Refresh** reads every game
again.

### Install

1. `plan_for` picks the build: the one chosen or kept by an interrupted install, else the newest
   public Windows build of generation 2. It reads its metadata and keeps the depots of the base
   game and of the chosen owned DLC (all by default) for one language; ownership comes from
   `embed.gog.com/user/data/games`.
2. `collect_files` reads the depot manifests. It refuses unsafe paths, merges paths that differ
   only by case, and leaves "support" files and links aside.
3. `Download::run` checks the disk space, then fills `.<Game>.slatty-partial`:
   - chunks come from the fastest of the CDN endpoints GOG lists, each measured on a first request;
     a chunk still waiting after three times the usual time is asked again from another endpoint,
     one such copy at a time, and the first answer wins;
   - two chunks per file are fetched at once and written at their offset as they arrive;
   - each chunk is checked against its compressed and decompressed MD5;
   - a file already there (a repair, an update, a resumed install) is hashed at the new chunk
     offsets, and chunks that match are copied from it instead of downloaded;
   - files are checked four at a time, a file of 64 MiB or more in parts on up to four threads,
     each on a thread at the lowest priority (`fsutil::in_background`);
   - each file is written under a temporary name and renamed. Files of 1 MiB or more are synced to
     disk before taking their name (`SYNCED_FROM`), so a resumed install keeps one of the right size
     without reading it again; smaller ones, quick to read, are checked again. The file system is
     synced once at the end for the rest;
   - a file that fails does not stop the others, except on a full disk.
4. The partial folder is renamed to the game folder.
5. The install record (build, language, files, each with its size and the date of its last change)
   is saved, and the game registered with its prefix, `prefixes/<id>`.

A **Linux build** takes another path (`installer::linux`), since GOG's content system has none:

1. `plan_linux` reads the game's and its DLC's Linux installers from
   `api.gog.com/products/<id>?expand=downloads,expanded_dlcs` and picks one per product for the
   language. An installer in several parts is left out. Its build id is `linux:<version>`, which is
   how a job tells its platform.
2. Each installer is a MojoSetup script followed by a zip. GOG's CDN serves byte ranges but not
   suffix ranges, so the exact size comes from the `Content-Range` of the first byte.
   `installer::zip` finds the zip's directory in the last 64 KiB (ZIP64 too) and shifts every offset
   by the script's length.
3. Only entries under `data/noarch/` are kept; a DLC's file replaces the game's at the same path.
   `LinuxDownload` fetches each file with a ranged request (eight at once), inflates it off the
   async threads, checks its size and CRC-32, and writes it as above. A dropped connection or an
   expired link (401, 403, 410) is tried again; an answer whose `Content-Range` names other bytes
   (another range, a file GOG replaced since) is refused. Links out of the game folder are never
   made.
4. The staged folder, its publication, the record and the job are a Windows build's. The game runs
   through `start.sh` with `Runner::Native` (see [Play](#play)).

### Interrupted and queued installs

An interrupted install keeps its job in the database and resumes with the same build, language
and folder. Its state tells a pause asked for (`paused`, resumed when asked) from a cut-off
(`downloading`, resumed by the interface at start-up). An install queued in the interface waits as
a `queued` job with the choices of its panel; the queue's order is a setting. A download the
interface paused itself, for a game or for **Download now**, goes back to the queue as a cut-off:
its resume is checked as one, and it goes on by itself, even beside a download paused on request.
Taken out of the queue, a download whose job is no longer `queued` (an install or offline
installers) is saved `paused` and listed with the stopped ones, its entry kept in a setting
(`downloads_set_aside`) so that it does not hold the queue, until the interface sees it paused on
request again, finished or discarded (not when it is only asked to resume, which can fail before it
starts); only a `queued` job, which has nothing downloaded of its own, is discarded.

The partial folder gets a mark (`.slatty-staged`, holding the game's id and the build) as its
download starts, which the rename carries into the game folder and the registration deletes:

- a folder already where the game goes without it (another launcher's copy, a modded one), or with
  another game's id, is never adopted, only refused;
- a download whose mark names another build than the one planned (GOG replaced a Linux installer)
  starts again from nothing: not all of it is the new installer's, and none of it would be
  recorded;
- a cut-off after the rename but before the registration is finished by checking the game folder
  in place.

A job whose folder is gone (a network share not mounted, a drive unplugged) stops as failed rather
than start again on the system disk. A download stopped because GOG could not be reached
(`Error::is_temporary`: network, 429, 5xx) stays `downloading` and holds the queue, asked again
every minute; any other error leaves it `failed`.

### Post-install setup

`setup::run` does what Galaxy does after an install, once per installed build, from the play flow
once the prefix exists, or with `slatty setup`:

1. Missing support files go to the game's support folder; shared dependencies, and GOG's script
   interpreter when the build uses it, go to `redist/`.
2. For the base game and each DLC, GOG's script interpreter runs when the build asks for it,
   otherwise the product's setup program, with Galaxy's arguments.
3. Shared redistributables are installed silently.

Commands are built by a pure function (`setup::commands`) and run under the session supervisor,
each finished before the next. A step fails on any exit code but 0 and the Windows Installer codes
that mean done (1638, 1641, 3010, and their low bytes through Wine). A run with a failed step leaves
the build not set up, so setup runs again at the next launch, up to `setup::SETUP_RUNS` (3) runs.
Programs run in a game's prefix get `PROTONFIXES_DISABLE=1`: a game's fixes can add arguments to
whatever runs with its id, which setup programs refuse.

On Windows the commands run directly, given the game's folders as Windows names them. A launch
runs them only once the person agreed (`PlayRequest::setup_agreed`, asked by `slatty launch`); a
program that needs administrator rights is started through Windows' prompt for them, outside the
session's job object ([ADR-0028](adr/0028-windows-asks-before-gogs-setup-at-launch.md)).

### Updates, language, DLC and build changes

`maintenance::reconfigure` handles four changes the same way: a newer build (`Change::Update`),
another build GOG offers, older or newer (`Change::Build`), another language, and another set of
DLC.

It records an `updating` job with the target just before the first file changes, so a change
refused or paused before (not enough space, GOG not answering) leaves the game playable. Then the
new file list is filled in place with the install's routine, GOG's binary patches applied where
GOG offers them, files the new build no longer has deleted if Slatty installed them, and
the install record rewritten. While the job exists, launching and verifying the game are refused,
and running the change again resumes it with the pinned build.

A `Keeper` (`installer::keeper`) goes through the change with the files' state from the record:

- Files not in that state (the person changed them, or 0.2.0 installed the game and noted none) are
  first read and compared with the installed and the new build (`Keeper::settle`).
- Before anything changes, `Keeper::ready` refuses when one of those left cannot be read, or when
  the disks lack room for the new files and the copies.
- `Keeper::keep` copies each of them to `backups/games/<id>/<time>/` right before it is replaced or
  deleted, not earlier: the person may change it until then. Whatever replaces or deletes a file of
  an installed game calls it first.
- The state of the files found right or written is noted for the new record. A change that stops
  half-way saves what was noted so far, and its error carries the copies made (`Error::Copied`), for
  the front end to tell (`maintenance::stopped`). Code that acts on an error's kind looks at
  `Error::cause`.

Automatic updates (`app/src/updates.rs`) take the games Slatty installed that are not held
on an older build (`maintenance::auto_update_candidates`), check them at start, at sign-in and every
six hours, and apply them one at a time through Manage's own update, once no game runs, no install
downloads and no cloud sync or other work on a game is busy. One being applied when a game starts
pauses with the download running (`App::hold_update`); its job is then taken as cut off
(`maintenance::resume_later`), and it goes on first once the game closes, or at the next start.
Whether a game is held back is decided
when its build is chosen: never when a queued or interrupted install resumes, by which time GOG may
list a newer build.

### Verify, repair, uninstall

Verify hashes every installed file against the installed build's manifest, and notes the state of
those found right in the install record; repair downloads only the damaged chunks of damaged files,
those the person changed copied first, as in an update. Uninstall deletes the files of the install
record still in the state it notes and nothing else, then folders left empty; it is refused, and
asks for a Verify, until the files were all looked at once (`InstallRecord::examined`). The prefix
stays unless asked, and then its `users` folder, Wine's registry files and `C:\ProgramData` are
copied to `backups/prefixes/` first. Verify, repair, updates and content changes refuse a game whose
folder is missing or empty (its drive not mounted).

### Play

`play::play`, for a game installed or added:

1. The game's id in umu's database (`umu::resolve`), from its Proton build's own copy, or umu's
   server when **Proton fixes online** is on.
2. An unfinished update is refused.
3. For an isolated game, umu's runtimes are refreshed (at most once a day) and the one the launch
   needs installed, outside the sandbox.
4. The launch command is built and checked first, so a game that cannot start says so first.
5. At the first launch, the Wine prefix is created (`wineboot`), then the post-install setup runs.
6. With Comet, its Galaxy service is registered in the prefix if it is not yet.
7. Cloud saves are synced; a conflict or an error stops the launch, the cloud out of reach does not.
8. Comet starts, for a Windows game that ships the Galaxy SDK and once **Achievements in game** is
   on (`comet::uses_galaxy`, `settings::game_achievements`).
9. The game runs under the session supervisor; Comet's unlocks are read as they come.
10. After the game: Comet stops, cloud saves are uploaded (not when the session's end is
    uncertain), play time is reported, and the achievements GOG recorded are compared with those
    before.

GOG is never asked anything about a game added by hand, and Linux builds skip setup, cloud saves and
Comet.

**On Windows**, a GOG Windows build is installed with `Runner::Native` and starts its program
directly, as its `goggame-<id>.info` says: no prefix, no umu, no Comet yet (M3.6). Its saves are in
the user's own folders (`platform::user_folder`). Proton, Wine, isolation and Linux games are
refused where they start (`platform::linux_only`,
[ADR-0027](adr/0027-linux-features-refused-on-windows-not-compiled-out.md)); Epic's games and games
added by hand are not played there yet.

`runner::game_launch_spec` and its redacted preview share the game command. The
[`environment` module](../crates/core/src/environment.rs) reads the global `launch_env` and
per-game `launch_env:<id>` settings. Each is a version 1 JSON object with a `variables` array
of name, value and enabled state. The editor reads on demand and saves off the interface
thread. A transaction checks the original list before replacing it. The game process receives
the merged variables, including when it is an emulator. Setup, Comet and the Steam client do
not receive them. See [ADR-0044](adr/0044-launch-environment.md).

The same command applies the saved launch choice and the per-game
`controller_compatibility:<id>` setting, off when absent. For Windows games through Proton,
it adds `sdlinput` to `PROTON_ADD_CONFIG` while
preserving the user's other options, and sets `PROTON_USE_SDL=1` and `PROTON_PREFER_SDL=1`.
UMU-Proton reads only `PROTON_ADD_CONFIG`, Proton-CachyOS only the two variables, GE-Proton all
three; set to 1, the variables also keep an inherited zero from cancelling the mode. Valve's
Proton builds have no SDL input mode and ignore all three. Setup tools do not receive these
additions. With the switch off, saved variables and options inherited from the launcher still apply.
The interface reads the switches at start, keeps them in memory and saves each change to the
settings table; no game folder or prefix is edited for the setting.

The input mode comes from [UMU-Proton's launcher](https://github.com/Open-Wine-Components/umu-proton/blob/proton_10.0/proton),
[GE-Proton's options](https://github.com/GloriousEggroll/proton-ge-custom#options) and
[Proton-CachyOS's options](https://github.com/CachyOS/proton-cachyos#proton-cachyos-config-options).
Actual controller behaviour remains a per-game, per-build check.

A **native Linux game** runs through `start.sh`: on NixOS inside `steam-run` when present (which
mounts an empty `/tmp` of its own, so temporary folders under `/tmp` become `/tmp`,
`runner::steam_run_temp`), else inside umu's Steam Linux Runtime 3.0 through a compatibility tool of
Slatty's own (`runner::runtime_tool`) rather than umu's `UMU_NO_PROTON`, which asks GitHub
at each launch; on other systems through the interpreter its first line names.

### Game sessions

A launch starts the running binary again (through `/proc/self/exe`, which still works after the
file was replaced by an update or a rebuild) with a hidden argument. That copy becomes the session's
supervisor: it marks itself `PR_SET_CHILD_SUBREAPER`, starts the game in a session of its own
(`setsid`: its own process group, which a stop signals, and no controlling terminal, so it cannot
type into the one Slatty was started in) and reports events as JSON lines. Processes that detach
(launchers that exit early, Wine services) are re-parented to it, so the session ends only when
no descendant is left. umu's `waitforexitandrun` already waits for Windows processes; the
supervisor is the safety net for everything else.

On Windows the supervisor is started again through `current_exe` and puts itself in a job object
before it starts the game, so that every process the game starts is in the job; the session ends
when the supervisor is the job's last process. A stop is asked through an event named after the
supervisor: the game's windows are asked to close, then its processes ended (`session::windows`).

The session's length is measured on a clock that stops while the computer sleeps
(`platform::Awake`; Windows' `Instant` does not). A session without a recorded end (a crash) is
reported at the next launch, and the upload after it is skipped.

### Game isolation

An isolated game (`Install::isolated`; Windows builds run through Proton by default) runs in the
container umu already uses, pressure-vessel from the Steam Linux Runtime. umu starts a Proton build
in it only when the build's `toolmanifest.vdf` names a runtime; `runner::container_of` refuses a
build made for the host (Proton-tkg) for an isolated game.

**What the container is told** (`runner::isolation_env`):

- `PRESSURE_VESSEL_HOME`: a home folder of the game's own, `homes/<id>`, mounted where the user's
  is; `HOME` set to it as well, since pressure-vessel shares the Steam installation it finds there;
- `PRESSURE_VESSEL_FILESYSTEMS_RW`: the game folder; `PRESSURE_VESSEL_FILESYSTEMS_RO`: umu's data,
  the redistributables and the game's support files; the prefix is shared by umu itself;
- `TMPDIR`, `TMP`, `TEMP`, `TEMPDIR` set to `/tmp`, private in the container (it shares the
  folders they name);
- `DBUS_SESSION_BUS_ADDRESS` and `DBUS_SYSTEM_BUS_ADDRESS` set to `disabled:`, so neither bus is
  shared;
- `PRESSURE_VESSEL_SHARE_HOME=0`, `PROTON_LOG_DIR` in the game's home, and every `STEAM_COMPAT_*`
  path variable, `STEAM_EXTRA_COMPAT_TOOLS_PATHS` and `STEAM_RUNTIME_SCOUT` emptied: the launch
  inherits the user's environment, and pressure-vessel turns each of these into a writable mount;
- for a Linux game, `WINEPREFIX` set to the game's home, which umu would otherwise take from
  `~/Games/umu/<id>` and share;
- `PRESSURE_VESSEL_SHARE_PID=0`: a process namespace of its own, so the game sees and signals only
  its own processes.

A Valve Proton build needs `$HOME/.steam/sdk64/steamclient.so`: the game's home gets `.steam/sdk64`
and `sdk32` folders with links to Steam's `linux64` and `linux32`, shared read-only
(`runner::steam_sdk_links`). Links the game itself put in its `.steam` are removed before each
launch (`runner::forget_steam_links`).

**The tools stay read-only.** umu shares the tools a game runs through with its container,
writable: its runtime, the Proton build, the runtime tool of a Linux game. An isolated launch
therefore runs umu inside bubblewrap (`runner::read_only_tools`): the system as it is, with those
bound read-only over themselves, by where they lead (`runner::bind`: bubblewrap cannot mount over a
link, which a `<project>-latest` build is). Each runtime's `var/`, its `.ref` lock files and a Valve
build's `dist.lock` stay writable; what a Valve build's script writes into its own folder after a
Steam update (SteamPipe's fixups) is done before the launch, outside the sandbox
(`runner::set_up_valve_build`). pressure-vessel then cannot hard-link the runtime and copies it
(reflinked on btrfs and XFS, written in full on ext4). umu cannot update a runtime it sees
read-only, so isolated launches set `UMU_RUNTIME_UPDATE=0`, and `runner::refresh_runtimes` updates
it at most once a day, outside the sandbox.

**No input devices of its own.** The same sandbox mounts each of `runner::INPUT_MAKERS`
(`/dev/uinput`, `/dev/uhid`, `/dev/userio`) the system has over itself with `--ro-bind`, which
bubblewrap mounts without device access: the node stays, but opening it fails, also in the `/dev`
pressure-vessel binds from this one. A game that opened one could make a keyboard and type into the
desktop ([ADR-0036](adr/0036-slattys-bar-against-the-market.md)). The `/dev/hidraw*` nodes of
FIDO security keys are masked the same way (`runner::security_keys`), told by the FIDO usage page
in their report descriptors under `/sys/class/hidraw`, and so are the terminals open, the
numbered entries of `/dev/pts` (`runner::open_terminals`): only those there at the launch, as the
game's `/dev` follows the system's, with `--ro-bind-try`, so one gone meanwhile does not fail it.
A fresh `/dev/pts` cannot be given instead: bubblewrap takes every source from the host's tree,
and hiding the folder would break the terminals a game makes. Gamepads (`/dev/input/*`, other
`/dev/hidraw*`) are left as they are: some controllers' configuration interfaces use a vendor's
page, as keyboards' do, so no wider rule tells them apart.

**Before each isolated launch**, `runner::sandbox` tries bubblewrap (`doctor::sandbox_problem`, a
few milliseconds): a sandbox, then one inside it. On Ubuntu 23.10 and later, without an AppArmor
profile, either can fail: the launch is refused with the reason, never run without isolation.

**What umu would share by itself.** umu shares, writable, the whole filesystem a game is on (the
first mount point above `STEAM_COMPAT_INSTALL_PATH`, else the program's folder). An isolated game
is therefore started without that variable and never by a path umu can open: a Windows program by
its `Z:\…` path, a Linux script through its interpreter (`sh`, `bash` or `dash` only). umu also
looks for its first argument relative to the working directory and the home folder: a file named
`sh`, `sc`, `wineboot` or `Z:\…\game.exe` the game wrote in its folder would make umu take the
folder for the game's. pressure-vessel shares the working directory as it is on disk, and splits
its path lists on every `:`. `runner::check_shared` refuses all of these for every command run
isolated, just before it starts.

**Outside the container**, the launcher itself works in the prefix and the game folder, where a
link the game planted could lead it out. For an isolated game, cloud sync refuses a save folder
that leads out of the prefix or game folder, the Galaxy service registration refuses to copy
through such a link, and an uninstall refuses to back up or delete a prefix whose `users` folder
leads out of it.

The ignored tests in `crates/cli/tests/isolation.rs` run each check through the real container,
with the same launch without the measure, or not isolated, as a control.

### Cloud sync

See [cloud-saves.md](cloud-saves.md) for the rules. The decision (`cloud::plan`) is a pure
function of the hashes. The sync then compares contents where GOG's listed hash changed, which can
turn a planned download or conflict into a file in sync, an upload or a deletion. The sync (`cloud::sync`) works against the `CloudTransport` trait: `GogCloud` for real
use, an in-memory transport with fault injection for the tests.

### Comet

Comet listens on the fixed port 127.0.0.1:9977, so only one runs at a time
([Known pitfalls](#known-pitfalls)).

- **Tokens.** Slatty passes them through Comet's Lutris importer: a 0600 file in a private
  folder under `$XDG_RUNTIME_DIR`, removed as soon as Comet listens, never in process arguments.
  `$XDG_RUNTIME_DIR` must belong to the user and be closed to others (`comet::private_dir`). Comet
  is taken as ready only once a listener of the user's own holds the port (`/proc/net/tcp`).
- **Exposure.** Comet hands the account's access token to anything that connects and asks, which
  is why it runs only once allowed. `COMET_LOG` keeps out of its log the messages that would hold
  the refresh token.
- **Shutdown.** Comet stops with SIGINT when the game ends, when the launcher drops it, and when the
  launcher dies (`PR_SET_PDEATHSIG`). It runs in a process group of its own, so a Ctrl+C in the
  terminal reaches the launcher only.
- **Unlocks as they come.** Comet records an unlock in its SQLite database at once and sends it to
  GOG later. `comet::Unlocks` opens that database read-only, never waiting on Comet's locks, and
  looks each second; `PRAGMA data_version` tells whether Comet wrote since. What was unlocked on
  GOG at the start, or dated more than a minute before it, is not new.
- **Galaxy service.** Some Galaxy SDK versions reach Comet only when a `GalaxyCommunication`
  Windows service exists. Before the first session with Comet, the play flow registers Comet's
  dummy service in the prefix (`sc create`, the `GalaxyClient\paths` registry value), then copies
  the executable to `C:\ProgramData\GOG.com\Galaxy\redists\`; the copy comes last, so its presence
  means the registration completed.

### Steam games

`core/src/steam` reads the local Steam client and never writes to it:

- `local` finds Steam (native or Flatpak; with both, the one signed in to last), its library
  folders, the account last signed in (`config/loginusers.vdf`), its games
  (`userdata/<account>/config/librarycache`), those installed (`appmanifest_*.acf`), and each
  game's play time and last session from `localconfig.vdf`, of which nothing else is kept: it also
  holds the client's download tokens;
- `appinfo` decodes `appcache/appinfo.vdf` (binary KeyValues, versions 40 and 41), only the apps
  asked for, and of them only the name, type, systems and images; `vdf` reads Steam's text
  KeyValues, bounded in size, depth and entries;
- `stats` reads a game's achievements from the client's stats files;
- `running` finds the games the client runs, from the user's own processes named `reaper` started
  from the client's folders, as `reaper SteamLaunch AppId=<id>`, but the one Slatty itself
  runs under when Steam started it (a non-Steam game on a Steam Deck); no other process's
  arguments are read;
- `library` turns them into library games, and `twins` pairs a GOG game with the Steam game it also
  is: by the Steam app ids gamesdb gives for it (`game.releases`), or, for a game gamesdb did not
  describe, by a title written alike;
- `client` builds the `steam://` addresses that ask the client to play, install, verify or
  uninstall, and hands them to `steam -silent` when it is in `PATH` (a client it starts stays in
  the tray), else to `xdg-open`;
- `web` asks Steam's Web API, once turned on, with the user's key from the keyring.

Every file is opened without waiting and read only when it is a regular file of bounded size
(`steam::open`); cached images only when they are not links.

In the interface (`app/src/steam.rs`), Steam's games are read at start off the interface thread
and merged into the library (`merge_steam`), which leaves out a Steam game owned on GOG too: its
GOG game's page offers it. What Steam installed and its play times are read again when the window
comes back to the front. After Play, and while a game runs, the client's games are looked at every
two seconds. What the client downloads comes from each game's manifest and from what Steam wrote so
far in `steamapps/downloading/<app id>`, every five seconds while something moves, every thirty
while the window is in front, not at all while it is behind.

### Epic games

`core/src/epic` signs in to Epic Games with the Epic Games Launcher's public OAuth client and reads
the account's library, as legendary does (see [epic-integration.md](epic-integration.md)):

- `auth` builds the sign-in address, reads the code from the page Epic ends on, exchanges it for
  tokens and refreshes them. The tokens go to the keyring (`credentials::save_epic`), the account
  id to the settings (`settings::epic_account`); `fresh` refreshes them under a lock shared by
  every process, since a refresh token is used up by the first answer;
- `library` lists the items the account owns, pages of Epic's library service, and asks the
  catalog about the new ones (`Source`, with a fake in its tests): their title, images and whether
  they are add-ons, left out with mods, Unreal Engine's marketplace and private sandboxes. The
  library and its covers are cached in `~/.cache/slatty/epic/<account id>/`, with the catalog
  items left out, so that the catalog is asked only about new items.

Installing one (`epic::install`) follows a GOG Windows install: the same job (`InstallJob`, its
build id `epic:<build version>`), partial folder and `.slatty-staged` mark, so that it resumes and
publishes its folder the same way, and the same install record and `Install`, to run through umu
and Proton in a prefix of its own. Only the plan and the download differ:

- `plan` asks Epic's launcher service for the newest Windows build, downloads its manifest without
  the token, checked with the SHA-1 the service gave, and reads it (`manifest`, decrypted with the
  build's keys when it is encrypted);
- `download` writes the build into the partial folder (`Download`, over a `ChunkSource`: Epic's CDN
  or, in tests, one in memory). It lists every part of every file to write, fetches the chunks in
  the order first needed, eight at a time (`buffered`), and writes each file part after part from
  them, keeping a chunk until its last use within a bounded cache. Each file goes beside its place
  (`.slatty-dl`), its SHA-1 computed as it is written and compared, then renamed; a resumed download
  first keeps the files already there that match, without downloading their chunks;
- the manifest and what launching needs (`EpicInstall`: the launch program and arguments, whether
  the game asks for an ownership token, its deployment of Epic's online services, the build's keys)
  are kept in `~/.local/share/slatty/epic/`, and deleted by an uninstall or `forget`.

Playing one goes through `play::play` as a GOG game does, without what is GOG's (cloud saves,
Comet, GOG's setup, play time reported). `runner::launch_spec` takes its program from
`epic::launch::task`; just before the session starts, `epic::launch::sign_in` asks Epic for a
sign-in code (and an ownership token when needed) and its arguments are added at the end of the
launch's, so that `launch-spec` never shows them. `umu::resolve` looks it up under the store `egs`.

Epic games are `epic-<app name>`: `paths::check_game_id` refuses them, so GOG is never asked about
one; `paths::check_owned_id` accepts them, as Slatty installs them. Automatic updates leave them out
(`maintenance::auto_update_candidates`). In the interface (`app/src/epic.rs`) the cached library
shows at start (`boot.rs` reads it) and is read again from Epic meanwhile; `merge_steam` puts its
games in the library beside Steam's. They install through the same drawer, queue and progress
as GOG's: `install::plan` and `install_stream` call `epic::install` for an Epic id, given the game
as the library describes it (`App::epic_game`), and play as GOG's do; their Game settings leave out
what is GOG's (version, language, DLC: `MaintenanceMsg::LoadContent` asks nothing), their Manage
drawer offers Verify, Repair, updates and Uninstall, and their play time is the time played here.
`epic::install::check` verifies against the manifest kept, asking Epic nothing, and repairs from
the CDN the build service names now; `epic::install::check_update` and `update` bring a game to
Epic's newest build as `maintenance::reconfigure` does a GOG game's: an `updating` job noted just
before the first file changes, the files Slatty installed that the build no longer has deleted
(`maintenance::remove_obsolete`), those that differ written. The front ends call these for an Epic
id in place of `maintenance::check`, `check_update` and `reconfigure`, which need a GOG session;
automatic updates check each store's games while signed in to it. Their achievements come from
`epic::achievements`: a game's page loads them in `App::load_achievements`; the Achievements tab
counts them from `EpicView::achievements`, read from the account's cache once its library shows,
then from Epic for the games missing (`EpicMsg::Counted`), four at a time, and kept apart from
GOG's overview.

Their cloud saves go through the same sync (`cloud::sync`): `epic::cloud::EpicCloud` lists the
files of the newest snapshot with their SHA-1, reads a file back from its chunks, and keeps the
uploads and deletions asked for until `CloudTransport::commit`, which sends them as one new
snapshot (`chunk::pack_save`, `manifest::write`); GOG's transport takes each at once and its
`commit` does nothing. A deletion's history goes only once the commit is sent. `SyncTarget::keep`
leaves out, on both sides, the files Epic's include and exclude lists do not keep. Its storage is
behind `epic::cloud::SaveStore`, so that tests run against one in memory. `play::play`, the
command line and the window call `epic::cloud::sync_game` / `sync_held` for an Epic id.

### Games added by hand

`core/src/added.rs`: an install with the id `local-<number>`, from a count in the settings never
given twice, and what it starts (`added/<id>.json`: program, arguments, working directory, relative
to its folder, checked to be still in it at each launch). There is no install record, which would
have GOG's setup, updates and checks run.

- `platform_of` tells a Windows program (`MZ`) from a Linux one (ELF, `#!`), whatever its name.
- `check_folder` refuses a folder an isolated game could reach more through: one holding the home
  folder or the whole disk, a folder of programs, another game's folder, one inside or holding it,
  one holding the default installation path (paths compared as resolved on disk).
- `run_installer` runs a Windows installer under the session supervisor in a prefix made for the
  game, where the game's folder (named after its title, made empty) is drive D: (`map_drive`, a
  `dosdevices/d:` link); isolated, that folder is the one shared writable and the installer's own
  is added read-only (`runner::windows_command_reading`). `NewGame::installed_by` then adds the
  program it installed with that id and prefix, or `discard_installer` throws it away, saves
  backed up, the game's folder removed only if empty. A program in the prefix (a launcher put on
  C:), or deeper in the folder installed into, keeps that folder as the game's when it holds
  anything, unless another is given. In the prefix, its task is then
  relative to the prefix (`Task::in_prefix`), the launch starts there (`launch_task`, and
  `runner::check_shared` takes a working directory in the prefix, shared already), and `locate`
  moves drive D: with the folder.
- `unpack` unpacks a Linux installer or archive without running it (a MojoSetup installer's
  `data/noarch` through `installer::linux`, a zip whole, a tarball through `protons::unpack_tar`)
  and lists the files with their size and modification time; `remove` deletes those alone, and
  only while they are as they were unpacked, never the game's other files.

`runner::launch_spec` starts the program as a GOG build's (Windows) or script (Linux; an ELF
program isolated through `sh -c`, an AppImage told to unpack itself).

### Emulated games

`core/src/emulated.rs`: an install with the id `emu-<number>`, from a count of its own in the
settings, never given twice. Its folder is the one holding its file, which other emulated games
may share, or the game's own folder for PlayStation 3, 4 and 5 games; which emulator starts it and
what it is given there are in `emulated/<id>.json`. It runs natively (`Runner::Native`), never
isolated (`install::set_isolated` refuses), and has no install record; `store::from_no_store`
tells it with the games added by hand wherever GOG must not be asked about a game.

- `Emulator` names each emulator, its system (kept in `LibraryGame::os`, which the library's
  system filter reads), the names of its program in `PATH`, the extensions it starts or how a
  game's folder looks, and its arguments: full screen, quitting with the game.
  `runner::game_launch_spec` starts it directly, without `steam-run` or umu: an emulator is a
  program of the user's system.
- `scan` walks the folders given, a few deep, links followed but each folder once, leaves out the
  games listed and those removed (`settings::forgotten_emulated`), and the files an `.m3u` playlist
  or a cue sheet names. Titles come from `PARAM.SFO` (PlayStation 3 and 4) or `param.json`
  (PlayStation 5), else from the file's name without its trailing tags. The interface runs it at
  the lowest priority (`fsutil::in_background`).
- `remove` forgets the game and never touches its files.

### Proton builds

`core/src/protons.rs`, once **Proton downloads** is on:

- the archive for this computer is downloaded from the project's GitHub release, resumed when cut
  off, checked against the release's SHA-512 sum before it is opened, then unpacked in
  `protons/.staging` (a `.tar.xz` made in blocks on up to four threads), nothing leaving its folder
  (paths that climb out, links out, special files are left out), and moved into place;
- each project has a `<project>-latest` link to its newest build, replaced in one step (`rename`)
  once a newer build is unpacked, never by an older version (the numbers in the names compared);
  `link_newest`, at start, gives a project without a link, or whose build was deleted, one to its
  newest build;
- `update` (once a day at start, once turned on) downloads the newest build of each project
  followed that way, keeps the build before and deletes older ones no game uses; a project that
  fails is reported beside the others;
- one lock (`protons.lock`) covers each change of the builds or links, so the interface and the
  command line never interleave;
- a build a game, an unfinished install or the default uses, or that a followed link leads to, is
  not deleted;
- `sync_shared`, once **Share with Steam and Heroic** is on, keeps one link per downloaded build in
  native Steam's `compatibilitytools.d` (numbered builds only; a name already taken is left alone)
  and removes only links leading into the builds folder. A failure there only leaves builds out of
  Steam and Heroic.

### Couch mode

`app/src/couch.rs`, `pad.rs` and `gui/src/ui/couch.rs`. The couch mode is another way around the same
state: it reads the same library, starts games, installs and downloads through the same messages
(`Select`, `ToggleFavorite`, `Play`, `InstallMsg`, `DownloadsMsg`, `OfflineMsg`), and its views
are drawn in place of the desktop's while `App::couch` holds its state.

- Iced 0.14 gives the focus only to text fields, not to buttons: the couch mode keeps its own
  focus (`Couch`: the tab, the row and cover on Home, the cover and first row shown in Library,
  the row and button in Downloads, the button on a game's page, the keyboard's key, the menu's
  item), moved by `Nav`, and draws it with the styles `couch_card`, `couch_button` and
  `couch_item`.
- `pad::moves` reads every gamepad through gilrs on a thread of its own, made at the first entry
  into the couch mode and kept for the whole run: on Linux each gilrs made leaves a thread behind.
  While the couch mode is off, it waits for the next entry without waking, and what a gamepad did
  meanwhile is not replayed (`pad::made_since`, by its age, so that a clock set back does not
  silence it). gilrs's default filters are off, as the one that drops small axis changes made it
  wait again after each, holding the repeats back, and so is its force feedback, whose thread
  wakes every 50 ms (`pad::open_gilrs`). It turns presses and the left stick into `Nav`;
  `Repeater` repeats a held direction (after 400 ms, every 110 ms), the stick moving once per
  lean. Gamepads are read whatever window is in front, so their moves are not sent while the
  window is behind another one or a game runs (`pad::set_away`, after each message): they would
  wake the launcher for nothing.
  The keyboard (`pad::key`) moves the focus too and types into the search.
- Its lists are kept like the library's (`library::Lists`): its library by shelf and search, the
  home rows (`App::home_rows`); a move changes no list (`Message::keeps_lists`). The focus is kept
  by place and by game (`Couch::home_games`, `Couch::card_game`; a move forgets the games, read
  again from the places): after each message, and before Home's key art is asked for, lists made
  again find the games it was on where they went (`App::refocus_couch`); not while a game's page
  shows, which draws no list, but once it closes. A game gone leaves the focus at its place; a row
  of Home gone sends the focus with its game to another row. Until the player moves or uses the
  focus (on Home, or on a shelf of Library), it stays on the first cover, whatever fills the rows
  or the shelf. Only the
  covers in view are built: a row of Home from the cover with the focus, and in Library the rows
  from `Couch::top`, moved so the focus stays in view.
- Its keyboard, achievements, menu and questions are layers over the page. The hints, which name
  the buttons to press in them, are a layer of their own above those (under the notification
  cards only), so the backdrop of the menu and the questions does not dim them; the page keeps
  their place empty, so it is laid out the same whatever is open.
- Install from a game's page plans the install with the defaults and starts it once planned
  (`App::start_planned`); a game's main button is the desktop page's (`App::main_action`).
- It starts with `--couch` or in a gamescope session (`XDG_CURRENT_DESKTOP=gamescope`,
  `GAMESCOPE_WAYLAND_DISPLAY`), full screen from the first frame. In a gamescope session it sets
  `WINIT_X11_SCALE_FACTOR=1` before the window opens, unless the user set it
  (`couch::x11_scale`): gamescope's Xwayland gives a Steam Deck's screen a scale of about 2, at
  which everything was drawn twice too large. Games started from there inherit it.
- Laid out for 1920×1080, it is enlarged on a larger screen through Iced's scale factor
  (`App::ui_scale`, from `App::fit_screen`), so it is drawn at the screen's pixels rather than
  small. `App::window` is then in the interface's units; the sizes Iced gives are converted back
  with the scale it last applied (`App::scale_factor`), so a size never feeds back into the scale.
  Key art and cover copies are sized from the screen (`App::screen`); the covers in view
  (`App::couch_in_view`) are asked for after each move.

## Storage

Paths follow the XDG variables; the defaults are shown.

| Kind | Location | Rebuilt from |
|---|---|---|
| Secrets | System keyring, or `~/.local/share/slatty/secrets/` when chosen | nowhere (sign in again) |
| State | `~/.local/share/slatty/state.db` (accounts, installs, jobs, sessions, sync history, settings, customisations) | nowhere |
| Install records | `~/.local/share/slatty/manifests/` | the file list: GOG, for the same build; the files' state: a Verify; the setup's state: nowhere |
| Epic's installs | `~/.local/share/slatty/epic/` | Epic, for the same build |
| Prefixes, isolated games' homes, backups | `~/.local/share/slatty/{prefixes,homes,backups}/` | nowhere |
| Games added by hand, emulated games | `~/.local/share/slatty/{added,emulated}/`, `custom/` (user's images) | nowhere |
| Setup files | `~/.local/share/slatty/{support,redist}/` | GOG |
| Proton builds, runtime tool | `~/.local/share/slatty/{protons,umu-runtimes}/` | GitHub; made again |
| Comet | `~/.local/share/slatty/comet/`, `~/.config/slatty/comet/` | GOG |
| Cache | `~/.cache/slatty/<user id>/` (GOG), `~/.cache/slatty/{steam,steamgriddb,scaled,art}/` | the network, or made again |
| Logs and locks | `~/.local/state/slatty/{logs,locks}/` | made again |
| Theme | `~/.config/slatty/theme.toml` | the user |

## Known pitfalls

What a newcomer breaks without knowing:

- **NixOS has no `/bin/bash`**, which GOG's Linux `start.sh` scripts need: native games start
  through `steam-run`, else umu without Proton (`runner::runtime_tool`); tests that spawn native
  games remove both from `PATH` ([testing.md](testing.md#automated-tests)).
- **umu's runtime cannot see `/tmp/nix-shell.*`**: tests that run Proton set `TMPDIR` inside the
  home folder.
- **`steam-run` mounts an empty `/tmp` of its own**: a temporary folder under `/tmp` that the
  environment names does not exist there (`runner::steam_run_temp` gives `/tmp` instead).
- **The environment is not always UTF-8**: `std::env::vars` panics on a single variable that is
  not, so it is read with `vars_os` or `var_os`.
- **umu and its container share more than they are told**: the folders, variables and Steam
  installation listed under [Game isolation](#game-isolation), and the user's whole environment;
  `PRESSURE_VESSEL_SHARE_HOME=1` in the user's environment wins over `PRESSURE_VESSEL_HOME`. An
  isolated launch keeps all of them out (`runner::isolation_env`, `runner::check_shared`).
- **Comet listens on the fixed port 127.0.0.1:9977**: another launcher's Comet (Heroic's) holding
  it makes Slatty's fail; `slatty doctor` reports it.
- **A rebuild can replace the running binary**: the session supervisor starts through
  `/proc/self/exe`, not `current_exe()`.
- **GOG's CDN serves byte ranges but not suffix ranges**, and the API's installer sizes are
  rounded: the exact size comes from `Content-Range`. GOG's content system has no Linux builds;
  they come from the offline installers, with the build id `linux:<version>`
  ([gog-integration.md](gog-integration.md)).
- **An Iced `stack` takes the size of its first layer** ([Interface](#interface)).

## Design decisions

Why the code is built this way, and what was rejected, is recorded one decision at a time in the
[architecture decision records](adr/README.md): the tools Slatty leaves external, the licence, the
database, secrets and third parties, sign-in, Linux builds, sessions, isolation, Proton builds,
Comet, cloud sync, Steam, the interface's framework and state, images and grids at 10,000 games,
the couch mode, and Windows hosts.

## Security principles

The protections are told from the user's side in [SECURITY.md](../SECURITY.md); in the code:

- no password field; tokens only in the keyring (Comet's short-lived 0600 handoff file aside), or,
  when the person chooses it, in 0600 files of their own (`credentials`, ADR-0040); never in
  process arguments or logs, wrapped in `Secret`;
- network errors stripped of their address (`Error::network`), since some GOG endpoints take tokens
  in the query string; the token sent only to `https://` addresses on `gog.com` (`http::gog_only`);
- Slatty's folders 0700 and its database 0600, set again at every start;
- on Linux, core dumps off for every Slatty process and the programs it starts
  (`platform::no_core_dumps`, first thing in `main`): a dump would hold the tokens, copied in
  buffers far beyond `Secret`; the Steam client and the desktop's programs get theirs back
  (`platform::with_core_dumps`) ([ADR-0037](adr/0037-core-dumps-kept-off.md));
- every request Slatty itself sends to a host other than GOG's has a switch in Settings,
  off until turned on, and a line in SECURITY.md, which also lists what the programs it starts
  contact (umu asks Valve about its runtime, Comet talks to GOG);
- no telemetry.
