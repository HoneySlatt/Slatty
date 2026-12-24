# 0045. How stored formats evolve: a format in each kept file, a newer one read without being rewritten, the database copied before migrating

- Status: Accepted; amends [0038](0038-long-operations-owned-by-the-core.md) (the database's copy
  kept before every migration, not only its own, and where it is kept)
- Date: 2026-12-24

## Context

Slatty keeps data it cannot fetch again, and a person may run an older build over it: going back
after an update that misbehaves, the command line and the window of two builds, a second machine
sharing the folder. The [audit of 2026-11-17](../audits/2026-11-17-architecture.md) (finding 5)
found no rule for it. On the code of 2026-12-24 (`41c2982`), what Slatty stores, and how each says
its format, is:

| What | Where | Its format said | What an older build does today with a newer one |
|---|---|---|---|
| The state database | `<data>/state.db` | `PRAGMA user_version`, one step per migration (13) | Refuses the whole database (`db::migrate`); nothing is copied before a migration |
| A game's platform and runner | `installs.platform`, `installs.runner` (JSON `{"kind": …}`) | No | A value it does not know fails `Install::list`, so the whole library; a field it does not know inside a known runner is dropped at the next save |
| The jobs' states | `install_jobs.state`, `offline_jobs.state`, strings | No | A state it does not know is resumed as a download; [ADR-0038](0038-long-operations-owned-by-the-core.md) decides their change |
| Settings | `settings` rows: plain values, lists joined by commas, JSON lists of paths | No | Ignores a key it does not know; a value whose shape changed fails |
| Launch variables | `settings` rows `launch_env`, `launch_env:<id>` ([ADR-0044](0044-launch-environment.md)) | `"version": 1` | A build that has them refuses a higher version and says so; 0.2.0 ignores them |
| Install records | `<data>/manifests/<id>.json`, for GOG's and Epic's games | No | Reads it and, when it saves it (setup at a launch, repair, update, DLC), drops the fields it does not know |
| Games added by hand | `<data>/added/<id>.json`, `<id>.unpacked.json`, `<id>.installer` (a path's bytes) | No | As install records; `UnpackedFile` reads an older shape of its list beside the newer one |
| Emulated games | `<data>/emulated/<id>.json` | No | An emulator it does not know leaves the game out of the library, saying nothing |
| Epic's installs | `<data>/epic/<id>.json`, beside the install record; `<id>.manifest`, Epic's own format | No | As install records |
| Sessions and API keys | The keyring, or `<data>/secrets/` ([ADR-0040](0040-secrets-in-files-when-chosen.md)): sessions as JSON, keys as they are | No | An unreadable session: the person signs in again |
| Caches | `<cache>/<user id>/library.json`, `overview.json`, `<cache>/epic/<account>/library.json`, `achievements.json`, images | No | Unreadable, they count as empty and are written again; `overview::load` and `epic::achievements::load_counts` return an error the interface reads so |
| The theme file | `<config>/theme.toml`, the person's, created once by Slatty when asked in Settings, never rewritten | No | A key it does not know refuses the whole file: the built-in theme is used and the mistake shown |

Left out, as no format of Slatty's or nothing to keep: Comet's files, Wine's prefixes, Proton's
and umu's builds and runtimes (`protons/`, `umu-runtimes/`), GOG's setup files (`support/`,
`redist/`), Steam's files, Epic's manifests, the saves and prefixes under `backups/` and `homes/`,
the cloud copies under `diagnostics/`, and the person's images under `custom/`, plain image files
named in `game_custom`. So are the marks whose meaning every build shares
(`installer::STAGED_MARK`, the `.slatty-dl`, `.slatty-patch` and `.part` names of unfinished
downloads), the locks and the logs.

Nothing has been lost yet. 0.2.0 has the same 13 migrations, and no stored structure has changed
since; the meaning of `sync_roots.identity` did, which going back to 0.2 survives by counting each
save folder as made again once ([CHANGELOG](../../CHANGELOG.md)). Two things were added since:
`<data>/secrets/`, which 0.2.0 does not know (going back to it with **Sign-in without the
keyring** on leaves the person signed out, the sessions still in their files), and the launch
variables, which 0.2.0 ignores (its games start without them). The first change is near:
[M5.3](../history.md#m53--game-files-the-person-changed) adds to the install record what tells a file
the person changed.

ADR-0038 already decided part of it: a new state of a job comes only with a migration, so that an
older build refuses the database rather than misread it; before its own migrations, a consistent
copy of the database is kept beside it, and going back means restoring that copy.

A rule protects only from the first build that applies it. 0.2.0, which people use, checks no
format in its JSON files: going back to it after a format changed still loses what it does not
know.

## Decision

The owner chose each point below on 2026-12-24, among the alternatives listed after it.

**Each file Slatty keeps and cannot fetch again says its format.** The install records, the files
of games added by hand and emulated, and Epic's installs carry `"format": N`, a number of their
kind of file, raised by any change to what they hold. A file without it is at format 1: every file
written until the build that adds the field to its kind. The field is named `format` because
`version` is already the game's version in an install record; the launch variables keep the
`version` they shipped with. `added/<id>.installer`, a path's bytes alone, has no room for a field:
a change to it takes a new file name.

**A newer file is read without being rewritten, when it says an older build may.** A file whose
change an older build can ignore (a field added, which it may do without) also carries
`"readable_from": M`, the oldest format that still reads it rightly; without it, only builds that
know its own format read it. A build that knows formats up to K, before a file at format N:

- K ≥ N: reads it, and writes it in its own format, as today;
- M ≤ K < N: reads it and never writes it. Whatever would rewrite it is refused, saying that a
  newer Slatty wrote it: among others repair, update, a change of DLC or language, moving,
  forgetting or uninstalling the game, and a launch that would record a setup the newer build did
  not run. Automatic updates leave it out. Playing a game the newer build set up goes on;
- K < M: does not read it. The game is shown as written by a newer Slatty and cannot be played;
  it is kept, never rewritten or deleted.

A game with two files, as an Epic game has (its install record and `epic/<id>.json`), takes the
stricter of the two. The refusal is an error, which the front ends show as any other: no new view.

**One entry a build cannot read never hides the others.** From the build that carries this rule, a
file or a row it cannot read leaves that one game shown as unreadable and kept, as ADR-0038 does
with a job's state it does not know; the rest of the library stays. Such an entry still counts as
using whatever it may name: what deletes or reuses something no game seems to use (Proton builds
no game uses, a game folder another game would take) refuses while one exists.

**A newer build never trusts a field to be there.** A field it added can be missing from a file an
older build wrote, 0.2.0 or one before this rule. Its absence means that nothing is known, and the
newer build then acts as for the most cautious case: a file whose content it cannot tell is taken as
one the person may have changed.

**Inside the database, the migration is the format.** A change to what a column means comes with a
migration, which an older build refuses, as ADR-0038 asks of the jobs' states. So does a new value
older builds cannot parse: a new kind of runner, a new platform, a new emulator. 0.2.0 and every
build before the rule above would otherwise lose their whole library over it; the reading entry by
entry stays, for an entry damaged otherwise. A setting is not a column: one whose value has a
structure carries its own version, as the launch variables do, or takes a new key when its meaning
changes, and needs no migration.

**What is fetched or made again carries no format.** A cache a build cannot read counts as empty
and is fetched again, as today. Sessions and API keys are made again by signing in or pasting the
key: a field added to a session is one Slatty can do without until the next sign-in. `theme.toml`
is the person's file and keeps its strict reading, which loses nothing; its conversion at the port
is [ADR-0034](0034-what-slatty-is-to-become.md)'s.

**Before migrating, the database is copied.** At each start that migrates the database, before its
first step, a consistent copy of it (SQLite's `VACUUM INTO`, as the file alone misses its journal)
is made under a temporary name, then renamed to `<data>/backups/state/state-<version>.db`,
readable by the user only (0600). Its version is read from the copy itself, so that a copy made
while another process migrated is named after what it holds; one of a version that needs no
migration is thrown away, and one already there for the same version is replaced. If the copy
fails, a full disk for one, the database is not migrated and Slatty does not start, saying why. The
copies of the three highest versions are kept; a lower one is deleted once a newer copy is made.
This extends ADR-0038's copy to every migration, and fixes where it goes.

**Going back to an older version is documented, not built.** The [user guide](../user-guide.md)
gets the steps:

1. quit Slatty;
2. move `state.db` aside, with its `-wal` and `-shm` files;
3. copy the copy of the older version out of `backups/state/` to `state.db`;
4. start the older build (`nix profile rollback`, or the flake at the older release's tag, or a
   checkout of it).

It says what is lost: whatever the database learnt after the copy. That covers games installed,
uninstalled or moved since (their folders as they are now, unknown to or missed by the older
build), jobs finished since, play time not yet reported, and the cloud sync's history, so that the
next sync shows conflicts, which are never resolved by themselves. Files in a newer format follow
the rules above. A newer database's refusal names the folder of the copies and the guide's
section.

**Each rule is built by the first milestone that needs it.** M5.3 puts `format` and
`readable_from` into the install record, and the reading of a newer one; if it adds a migration, it
also builds the copy and the guide's steps. Every other kind of file gets its format with its first
change. The copy comes at the latest with the first migration, ADR-0038's if none comes earlier.

**No release during the pause carries these rules.** Going back from a later build to 0.2.0 remains
unprotected; the rule that a newer build never trusts a field to be there is what covers it.

## Alternatives considered

- **One number for all the data** (a file in `<data>` or a row of the database): one check at
  start. But a change to one kind of file stops everything an older build does, and the number
  and the files can disagree after a failure half-way. Rejected.
- **No number, additions only, an older build keeping on rewrite the fields it does not know**:
  nothing is ever refused. But a field kept that way can turn wrong (the hash of a file the older
  build just replaced), and no change other than an addition is possible. Rejected.
- **An older build refuses every newer file**: simplest. But after going back, every game a newer
  build touched would no longer play, even when nothing it needs changed. Rejected.
- **As today, a newer file read and rewritten without what the build does not know**: no cost.
  M5.3's record of the person's files would vanish silently. Rejected.
- **A new kind of runner or emulator without a migration**, older builds showing that one game as
  unreadable: going back keeps the database. But it protects only once a build reading entry by
  entry was in use before the new kind, which 0.2.0 is not. Rejected.
- **Every copy of the database kept**, as saves' backups are: going back any distance. Its cost in
  disk is not measured, and backups that grow without bound are already
  [debt](../debt.md). **Only the last copy kept**: going back by one version only. Both rejected
  for three.
- **A command that restores the copy** (`slatty data restore`): fewer mistakes by hand, but code
  and a command to keep. **Migrations undone by a newer build**: nothing learnt since is lost, but
  each migration needs a reverse with its test, some cannot be reversed, and ADR-0038 relies on
  the refusal. **Going back not supported, and said so**: against safety first. All rejected for
  now; the command may come when a person needs it.
- **A milestone before M5.3 building every rule at once**: everything in place before the first
  change, but one more exception to the pause, with ADR-0041 to amend. Rejected.
- **A 0.2.1 carrying the checks before M5.3's change**: going back would land on a protected build.
  A release during the pause; rejected by the owner.

## Consequences

- M5.3 grows: the install record's `format` and `readable_from`, an older build's refusal to
  rewrite a newer record, and a missing field read as unknown, each with a failing test first; the
  copy and the guide's steps if it migrates the database.
- ADR-0038's milestone keeps its migrations and its refusal; its copy follows this ADR.
- The copies are the first thing under `backups/` that Slatty deletes: the user guide, which says
  it never does, changes with the milestone that builds them.
- The copy runs at a start that migrates: its time and size at 10,000 games are not measured, and
  are measured against start-up's budget by the milestone that builds it.
- What stays to be paid is in [the debt](../debt.md): the kinds of files without a format until
  they change, the reading entry by entry, and 0.2.0, which nothing protects.
- Each new kind of stored file starts with `"format": 1`, under this ADR.
