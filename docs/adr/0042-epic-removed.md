# 0042. Epic removed from Slatty, and what it left behind cleaned

- Status: Accepted; amends [0034](0034-what-slatty-is-to-become.md) (Epic is no longer one of
  Slatty's stores, nor one of its optional pieces) and
  [0041](0041-data-fixes-and-a-watch-during-the-pause.md) (a fifth milestone during the pause, which
  removes interface parts)
- Date: 2026-12-16

## Context

Slatty 0.2.0 shows, installs, launches, updates and syncs the saves of the games a person owns on
the Epic Games Store, and reads their achievements: `crates/core/src/epic` (about 7,800 lines with
their tests, all reverse engineered, see [epic-integration.md](../epic-integration.md)), and Epic's
branches in some thirty files of the core, the interface's state, the window and the command line.
[ADR-0034](0034-what-slatty-is-to-become.md) placed Epic among Slatty's stores, as an optional piece.

On 2026-12-13 the owner chose to remove Epic entirely, and on 2026-12-16 gave the reason: Epic is
contrary to Slatty's values.

Someone who used Epic in 0.2.0 has on their computer:

- Epic's sign-in: a token in the system keyring (`epic:<account id>`) or in `<data>/secrets`
  ([ADR-0040](0040-secrets-in-files-when-chosen.md)), and the `epic_account` setting;
- the cached library and its covers, in `~/.cache/slatty/epic/<account id>/`;
- for each Epic game installed: its folder, its Wine prefix in `prefixes/epic-<app name>/` (where
  most saves live), its install record and job in the database, and what launching it needs in
  `<data>/epic/` (its manifest, its program and arguments, the build's keys);
- downloads not finished: hidden partial folders beside the install path, up to several gigabytes;
- Epic's cloud history in the database, and the backups of Epic saves in `backups/`;
- play time, and the person's own settings for each game (`game_custom`).

## Decision

**Epic is removed, whole.** Its module, its branches, its settings, its sign-in, its views and its
documents go. Git's history keeps the code. Steam, games added by hand and emulated games stay.

**Epic's games disappear from the library.** They are not turned into games added by hand. A game
id that starts with `epic-` is still recognised (`store::of`), so that it is never taken for a GOG
id, and then left out everywhere: the library, automatic updates, resumed installs, setup.

**What Epic left behind is cleaned**, by the core, at each start until nothing is left, and never
on the interface's thread:

- the Epic token, deleted where it is kept (keyring or file), then the `epic_account` setting; a
  locked keyring (the Steam Deck's Game Mode) leaves both for the next start;
- the cached library and covers;
- each Epic game's install record, install job, Epic's cloud history and `<data>/epic/`, under the
  game's lock, so that a 0.2.0 still running is never cut off in the middle of an install or a game;
- the partial folder of each Epic download not finished (`<folder>.slatty-partial`, which its job
  names), as `installer::restart` deletes it, and nothing else.

**Never deleted:** a game folder, even one moved into place but never registered; a Wine prefix;
the backups; play time; the person's own settings for a game. The CHANGELOG says where Epic's
games and their saves are, and how to add one back by hand.

**The interface only loses parts.** The removal deletes Epic's views, its Settings section and its
filter in Iced, an exception to [ADR-0030](0030-ported-second-onto-uwui.md) and
[ADR-0041](0041-data-fixes-and-a-watch-during-the-pause.md) for removal only. Nothing new is shown:
no notice in the window, the CHANGELOG tells.

**It runs as a milestone during the pause**, M5.5, before M5.2. The cleaning code stays until the
format policy that M5.2 decides says how long data of an older version is read.

## Alternatives considered

- **Epic's games kept as games added by hand, under their id**: their prefix, saves, play time
  and settings stay in the library, and the game launches when it needs no Epic sign-in. The
  owner chose to let them disappear.
- **A minimal Epic path kept for uninstalling**: not a removal, and it keeps Epic's branches in the
  interface. Rejected.
- **Epic as a Cargo feature off by default**, which ADR-0034's optional pieces allowed: the code
  stays, compiled, tested and maintained. Rejected by the owner.
- **Clean only the sign-in and the cache**, keeping install records, cloud history and partial
  downloads so that going back to 0.2.0 finds its games: the owner chose to clean everything.
- **Clean nothing**: no cleaning code, but Epic's token stays in the keyring for good, and nothing
  left in Slatty can remove it. Rejected.

## Consequences

- Someone updating loses Epic's games from Slatty. Their folders and prefixes stay; a game added
  back by hand gets a new prefix, so its saves must be copied from `prefixes/epic-<app name>/`.
  Saves newer in Epic's cloud than on the computer are not downloaded: syncing them in 0.2.0
  before updating keeps them.
- Going back to 0.2.0 afterwards finds no Epic game and no Epic sign-in: the person signs in again
  and installs again. The token is deleted on this computer, not revoked at Epic.
- The `epic-` prefix of game ids stays reserved, so that an old id is never read as another store's.
- [ROADMAP.md](../ROADMAP.md) loses Epic from its vision, Stage 3's exit, Stage 8's achievements,
  automatic updates and the quality bar's downloads; Stage 2's history keeps it, as it happened.
- [epic-integration.md](../epic-integration.md) and Epic's parts of the other documents go with the
  code; history and audits keep what they record.
