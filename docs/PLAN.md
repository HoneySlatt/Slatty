# Plan

This file says what is being worked on now: the milestones of the current stage, their status and
how each one is checked. The known debt is in [`debt.md`](debt.md); direction beyond this stage is
in [`ROADMAP.md`](ROADMAP.md); decisions are in [`adr/`](adr/README.md). A *stage* is a step of the
roadmap; a *milestone* is a small, verifiable step of a stage.

Every milestone ends with the definition of done in [`AGENTS.md`](../AGENTS.md#definition-of-done).

## Current

- **Stage 3 — Windows** ([ADR-0022](adr/0022-windows-hosts.md)): a GOG game installs and plays on
  Windows from the command line ([M3.3](#m33--play-a-gog-game)), checked by the owner on Windows 11
  with one failure open. What Slatty depends on Linux for, and the port's open questions, are in
  [windows-port.md](windows-port.md).
- **During the pause, now** ([ADR-0041](adr/0041-data-fixes-and-a-watch-during-the-pause.md),
  the owner's choice of 2026-12-13): [M5.1](history.md#m51--a-cloud-file-sent-again-with-the-same-content)
  to [M5.4](#m54--a-watch-for-new-versions), two problems of data in 0.2.0, the compatibility of
  stored formats and a watch for new versions. M5.1 is done; [M5.5](#m55--epic-removed), Epic
  removed ([ADR-0042](adr/0042-epic-removed.md), the owner's choice of 2026-12-13 and 2026-12-16),
  comes next, then M5.2.
- **Paused** ([ADR-0025](adr/0025-paused-after-m3-3-until-slime-ui.md)) until uwui's plan opens
  Slatty's port, whole, in uwui's first stage ([ADR-0030](adr/0030-ported-second-onto-uwui.md),
  [ADR-0034](adr/0034-what-slatty-is-to-become.md)); until then Iced receives bug fixes only. What
  Slatty asks of uwui is in [uwui-needs.md](uwui-needs.md).
- **Rust toolchain**: keep the current toolchain and the declared minimum of Rust 1.90 during
  the pause. Reassess the stable release available when Stage 5 starts
  ([ADR-0039](adr/0039-rust-toolchain-review-at-resumption.md)).
- **The bar, set against the market** on 2026-11-08
  ([ADR-0036](adr/0036-slattys-bar-against-the-market.md)): Steam and Heroic measured on the
  moments of play, the lowest tier measured before 0.3, features placed in their stages
  ([ROADMAP.md](ROADMAP.md#quality-bar)). Slatty's present build times, as a floor: the owner's go
  given on 2026-11-11; `scripts/compile-times.sh` ([testing.md](testing.md#build-times)) waits
  for a machine at rest, which agents' sessions did not leave, and has not yet run to its end.
  The laptop: its memory runs at 2,400 MT/s, not the module's 3,200; its display, storage and
  driver are still to read. The high tier is a new machine since 2026-12-18, not yet measured
  ([ADR-0043](adr/0043-a-new-machine-for-the-high-tier.md)).
- **At the resumption**: Stage 5, the interface on uwui, released as 0.3 once its exit holds. Its
  first milestone measures Iced again on the new high tier
  ([ADR-0043](adr/0043-a-new-machine-for-the-high-tier.md)), then, under Iced, moves the rules of
  `slatty-app`'s `update` into pure models with their tests, and the queue, the jobs' states and
  automatic updates into the core
  ([ADR-0038](adr/0038-long-operations-owned-by-the-core.md)), with the foundations of
  [ADR-0041](adr/0041-data-fixes-and-a-watch-during-the-pause.md): errors as data, the store
  routing in the core, the state's tests out of the Iced crate, the toolchain reviewed and chrono
  replaced; then the views on uwui, in signals
  over them, with French and accessibility at level AA. Read first [the known debt](#known-debt)
  and the open decisions of [ROADMAP.md](ROADMAP.md#open).
- **A fix during the pause, 2026-12-12**: on the owner's Steam Deck, Game Mode could not unlock
  the keyring, so play time, achievements and cloud saves failed there. The owner chose
  **Sign-in without the keyring** ([ADR-0040](adr/0040-secrets-in-files-when-chosen.md)); checked
  against a throwaway gnome-keyring locked with no prompter, not yet in a real Game Mode session.
- **The audit of 2026-11-17** ([audits/2026-11-17-architecture.md](audits/2026-11-17-architecture.md))
  found what to do before and during the port; ADR-0041 places its findings.
- **Then** Stage 6, the Steam Deck (0.4); Stage 8, saves everywhere (0.5); the rest of Stage 3,
  Windows (0.6), M3.3's open checks first; then Stages 4, 10, 9 and 11
  ([ROADMAP.md](ROADMAP.md#4-stages)).

## Status

| Milestone | Goal | Status |
|---|---|---|
| [M3.1](history.md#m31--the-windows-build-environment) | Slatty can be built for Windows from Linux | Done 2026-10-28 |
| [M3.2](history.md#m32--everything-builds-for-windows) | Every crate builds for Windows, and the core's tests pass under Wine | Done 2026-11-05 |
| [M3.3](#m33--play-a-gog-game) | A person plays a GOG game on Windows from the command line | Checked on Windows; one failure open |
| [M5.0](history.md#m50--iceds-figures-measured-again) | Iced's figures measured again by a command, the reference for uwui's port | Done 2026-11-05 |
| [M5.1](history.md#m51--a-cloud-file-sent-again-with-the-same-content) | A cloud file sent again with the same content is not downloaded again | Done 2026-12-14 |
| [M5.5](#m55--epic-removed) | Epic removed, and what it left behind cleaned | Next |
| [M5.2](#m52--the-compatibility-of-stored-formats) | How stored formats evolve, decided | After M5.5 |
| [M5.3](#m53--game-files-the-person-changed) | Repair, updates and uninstall keep the files the person changed | After M5.2 |
| [M5.4](#m54--a-watch-for-new-versions) | Slatty is told of new versions of Rust, its crates and its flake's inputs | After M5.3 |
| [M3.4](#m34--steam) | A person plays Steam's games on Windows | After Stages 5, 6 and 8 |
| [M3.5](#m35--games-added-by-hand) | A person adds a game from no store on Windows | After Stages 5, 6 and 8 |
| [M3.6](#m36--achievements) | Achievements through Comet on Windows | After Stages 5, 6 and 8 |
| [M3.7](#m37--packaging) | A zip a person can download and run | After Stages 5, 6 and 8 |
| [M3.8](#m38--real-checks) | Checked by a person on Windows 10 and 11, and documented | After Stages 5, 6 and 8 |

## During the pause

Four milestones before Stage 5, none touching the interface
([ADR-0041](adr/0041-data-fixes-and-a-watch-during-the-pause.md)). Each one whose behaviour a person
sees puts its choices to the owner first. M5.5 was added on 2026-12-16
([ADR-0042](adr/0042-epic-removed.md)) and runs before M5.2.

### M5.5 — Epic removed

- **Goal.** Epic is gone from Slatty, and what it left on a person's computer is cleaned as
  [ADR-0042](adr/0042-epic-removed.md) decides; no game folder, prefix, backup, play time or game
  setting is deleted.
- **Delivers.** `crates/core/src/epic` and every Epic branch removed, in the core, `slatty-app`,
  the window (its views, Settings section and filter: removal only) and the command line; `epic-`
  ids still recognised and left out everywhere, automatic updates, resumed installs and setup
  included; the cleaning in the core, at each start until nothing is left, off the interface's
  thread, each game's part under its lock; the documents (epic-integration.md removed, Epic's
  parts of the others), the CHANGELOG saying where Epic's games and saves are.
- **Done when.** A test for each thing cleaned fails before and passes after, on a profile made as
  0.2.0 leaves it, with a locked keyring and a game held by its lock among them; a test that
  nothing never deleted is touched; no `epic` left in the code but the reserved prefix and the
  cleaning (`rg -i epic crates`), each remaining line explained.

### M5.2 — The compatibility of stored formats

- **Goal.** An ADR, without code: how each stored file says its format, what an older build does
  with a newer file, the database copied before a migration, and how a person goes back to an
  older version ([debt](debt.md)).
- **Done when.** The owner decided, and the ADR is written.

### M5.3 — Game files the person changed

- **Goal.** Repair, updates and uninstall no longer lose a file the person changed, such as a
  mod's ([debt](debt.md)); the formats touched follow M5.2.
- **Done when.** A test for each of the three operations fails before and passes after; the owner
  chose what happens to a changed file.

### M5.4 — A watch for new versions

- **Goal.** Slatty is told of new releases of Rust, of its crates and of its flake's inputs; the
  watch changes nothing by itself.
- **Done when.** The owner chose the tool, and it reported once, in CI or on a schedule.

## Stage 3 — Windows

Slatty on Windows 10 and 11 (x86-64), from the same code base, built and tested from Linux; Windows
games played directly, without Proton; what only Linux has stays Linux's
([ADR-0022](adr/0022-windows-hosts.md)). Up to M3.3 from the command line; M3.4 to M3.8 come after
Stage 5, which brings the window on uwui, and Stages 6 and 8, and are planned again then, with what
Stage 8 adds that needs no Linux ([ADR-0025](adr/0025-paused-after-m3-3-until-slime-ui.md),
[ADR-0034](adr/0034-what-slatty-is-to-become.md)). Linux behaves exactly as before at
every milestone.

### M3.3 — Play a GOG game

- **Goal.** A person installs and plays a GOG game on Windows, from the command line.
- **Delivers.** A Windows build installed (the download code is shared), started directly, its
  session followed and stopped through a job object, play time recorded, GOG's setup run with the
  person's consent for administrator rights, cloud saves in the real folders. The Linux-only
  features (Proton, umu, isolation, Linux installers, Proton builds, the Galaxy service in a prefix)
  refused on Windows where they start, with `Error::Unsupported`
  ([ADR-0027](adr/0027-linux-features-refused-on-windows-not-compiled-out.md), the owner's choice
  over compiling them out).
- **Done when.** The flow's tests pass under Wine, and a person ran it on Windows.
- **How to test.** `nix develop .#windows -c cargo test -p slatty-core -p slatty-cli`, in
  `scripts/check.sh`'s `windows` part.
- **By hand.** Install, play and sync a GOG game on Windows 10 or 11: the steps are in
  [testing.md](testing.md#checks-on-windows).
- **Where it stands.** Open: a launch right after `slatty cloud sync` downloaded all 10 of Hollow
  Knight's saves, which that sync had found unchanged. Slatty logs no sync: the backups it made
  then, kept in the virtual machine under `%APPDATA%\slatty\data\backups`, are what can show why.
  The likely cause, a save GOG Galaxy sent again with the same content
  ([M5.1](history.md#m51--a-cloud-file-sent-again-with-the-same-content), fixed since), holds if
  each file backed up under `local` then is identical to the cloud's copy of that time; the
  owner compares them (`slatty cloud diff` gives the cloud's copies as they are now).
  Not checked: play time sent (the session lasted under a minute, which is not sent), a session
  across the computer's sleep, and whether [the fixes made since](history.md#m33--play-a-gog-game)
  work on Windows itself. These wait for the window (Stage 5). Comet stays off on Windows (M3.6).

### M3.4 — Steam

- **Goal.** A person plays Steam's games on Windows.
- **Delivers.** Steam found from the registry, its games listed, played, installed and uninstalled
  through the client, the game running found (Epic removed, [ADR-0042](adr/0042-epic-removed.md)).
- **Done when.** The tests pass under Wine, and a person ran it on Windows.
- **By hand.** Play a Steam game on Windows.

### M3.5 — Games added by hand

- **Goal.** A person adds a game from no store on Windows.
- **Delivers.** Programs, archives and installers added on Windows.
- **Done when.** The tests pass under Wine, and a person added and played one on Windows.

### M3.6 — Achievements

- **Goal.** Achievements through Comet on Windows.
- **Delivers.** Comet on Windows, and whether GOG Galaxy's service is needed there
  ([windows-port.md](windows-port.md#open-questions)).
- **Done when.** A person unlocked an achievement in a game on Windows, reported to GOG.

### M3.7 — Packaging

- **Goal.** A zip a person can download and run.
- **Delivers.** A zip with `slatty.exe` and the licences, built by Nix. A release for Windows is
  published only once M3.8 passes.
- **Done when.** The zip built by Nix runs on Windows.

### M3.8 — Real checks

- **Goal.** Slatty checked by a person on Windows 10 and 11, and documented.
- **Delivers.** The checks recorded in [compatibility.md](compatibility.md); the command line's and
  the user guide's Windows parts; SECURITY.md (where secrets and files live on Windows); the README.
- **Done when.** The stage's exit in
  [ROADMAP.md](ROADMAP.md#stage-3--windows--06) holds.

The stage closes with a stage audit, every dimension of the project's method, before 0.6 is
released: mutation testing (`cargo mutants`) first on cloud sync, installs and uninstalls
([ADR-0024](adr/0024-hardware-tiers-and-the-budgets-of-the-whole-loop.md)). Audits are recorded in
[audits/](audits/).

## Known debt

What is known to fall short, and where each item is to be paid, is in
[debt.md](debt.md).

## Ideas

Not planned work: each says what it is and what it would gain. The owner decides which become
milestones.

- **GOG's services checked against the real ones**, on a schedule, read-only: a change of GOG's
  (a new GOG Galaxy is announced for 2027) found before a person meets it. It needs a GOG account
  where the check runs ([ADR-0041](adr/0041-data-fixes-and-a-watch-during-the-pause.md)).
- **A Windows runner in CI** for the core's tests, beside Wine: Wine let through no false failure
  but is not Windows (NTFS's file index, POSIX renames, junctions behave as Windows does only
  there).

A finished milestone moves to [`history.md`](history.md), leaving its row in the status table; a
finished stage moves there in a few lines. This file holds the current stage only, within 2,000 words
(`scripts/check.sh` refuses more).
