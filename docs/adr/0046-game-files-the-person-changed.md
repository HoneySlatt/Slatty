# 0046. A game file the person changed is copied before it is replaced, and never deleted by an uninstall

- Status: Accepted
- Date: 2026-12-24

## Context

A mod often replaces a file of the game. The install record listed the paths and sizes of the files
Slatty wrote, and nothing of their content, so the
[audit of 2026-11-17](../audits/2026-11-17-architecture.md) (finding 1) found that a repair or an
update replaced such a file, and an uninstall deleted it, without a word or a copy. 0.2.0 does so.

Something must tell a changed file from an intact one, without reading a game of 100 GB again at
each uninstall. What GOG and Epic list tells what a file should be, but GOG can stop offering a
build, and a Linux build is an installer GOG replaces with each version. Games added by hand already
delete a file only while its size and date are those it was unpacked with (`added::remove`).

The games 0.2.0 installed have a record that knows none of this.

## Decision

The owner chose each point below on 2026-12-24, among the alternatives listed after it.

**A changed file is told by its size and the date of its last change.** Slatty notes both in the
install record when it writes a file, and when it reads one and finds it to be the build's. A file
in another state than the one noted, or of which nothing is noted, is taken as one the person may
have changed ([ADR-0045](0045-how-stored-formats-evolve.md): what is not known is the most cautious
case). A link counts by its own state, never by what it leads to.

**Repair and updates copy it, then go on.** An update here is anything that brings the folder to
another list of files: a newer or another build, a language, a DLC, by itself or on request. A
changed file is copied to `<data>/backups/games/<game id>/<date and time>/`, at its place in the
game's folder, and flushed to the disk. So is a file the person added where the new build brings
one. The same holds for an install resumed after its folder was put in place. Slatty never deletes
the copies. A file whose size and date are those noted but whose content is wrong is damaged, not
changed: it is repaired without a copy.

- **The copy comes right before the file is replaced or removed**, once its new version is
  downloaded: what the person saves during the download is copied too. A file changed again after
  its copy is copied a second time, under `copy-2/` in the same folder.
- **What can refuse does so before anything changes**: a file that cannot be read, so not copied,
  and the room for the new files and the copies, counted together when they share a disk. The
  person moves or deletes the unreadable file, then tries again.
- **If a copy fails later, the file is not replaced and the operation stops.**
- **The person is told where the copies are**, also when the operation then fails or is paused.

**Uninstall leaves it in place**, listed with the files kept, as those Slatty never installed are.

**A game whose files were never noted is not uninstalled before a check.** For a game 0.2.0
installed, the uninstall is refused, and asks for a **Verify** first. Verify, repair and update note
the files they find right. Once one of them went to its end, the uninstall works as for any game;
one cut short noted some files only, and the uninstall stays refused. A game GOG no longer offers in
its build cannot be verified: an update notes its files too, and `slatty forget` drops the game
without touching them.

**The first update of such a game compares before it copies.** The files not in a noted state are
read and compared with the installed build and the new one, and those that match neither are copied.
Later updates do the same: a file whose date alone changed is not copied. When the store no longer
describes the installed build, which is always so for a GOG Linux build once a new version is out,
every such file replaced or removed that is not already the new build's is copied. When the store
cannot be reached for now, the update stops, to be tried again.

**The install record moves to format 2, readable from 1.** Each file gains an optional `modified`,
in seconds and nanoseconds since 1970, and the record `examined`: whether every file was looked at,
by an install, a whole check or a whole update. An older build that applies ADR-0045 plays the game
from a newer record and changes nothing; a record that says no older build can read it is refused
whole. 0.2.0 checks no format: it reads the record and drops both when it saves it, and the newer
build then takes the files as never noted. The record is no longer indented, as every one is read
when the window starts. No migration of the database is needed.

## Alternatives considered

- **A hash of each file in the record**: sees every change, even one that keeps the size and date.
  Slatty would read the whole game at each uninstall, or trust the date anyway, and hash each file
  written by a Linux build or a patch once more. Rejected.
- **Comparing with the store's list at each operation**: nothing to note. It needs the network and an
  account to uninstall a game, and fails once the store drops the build. Rejected, but for the first
  update of a game never noted.
- **Refusing to repair or update a modded game**, or **asking file by file**: nothing is replaced
  unseen. Automatic updates would stop on every modded game, and the question needs a new view, which
  Iced does not get. Rejected.
- **Leaving the changed file in place during an update**: the mod goes on. But it would be an old
  build's file among the new one's, which can keep the game from starting. Rejected.
- **An uninstall that deletes the changed files after a copy**: the folder is emptied. A heavily
  modded game would be copied whole, unasked, on the system's disk. Rejected.
- **For the games of 0.2.0, an uninstall that deletes as before** loses the file this ADR protects;
  one that **leaves every file** frees no space and leaves the person to delete the folder. Both
  rejected.
- **For their first update, a copy of every file replaced**: no comparison to write, but tens of
  gigabytes for a large update of an intact game. Rejected where the old list can be had.

## Consequences

- **What it takes as changed though the person did nothing**: a file the game itself or GOG's setup
  rewrites; every file of a folder copied without its dates (Slatty compares them with the builds
  at the next update, and a Verify notes them); every file an update had written when the power was
  cut or Slatty killed, as their states are saved when it ends, fails or is paused (finishing the
  update finds them right again). An uninstall leaves these files, so the folder stays more often,
  and must be moved or deleted before the game is installed there again.
- **What it misses**: a file changed by a tool that gives it back the exact size and date.
- The copies grow without bound, as the saves' do ([debt](../debt.md)).
- A copy is made whole: a pause waits for the file being copied, not for those after it. On a file
  system that can share blocks (btrfs, XFS), a copy on the same disk costs neither time nor space;
  the room is checked as if it did.
- Each run of an update cut off and resumed names the copies it made itself, in a folder of its own.
- An instant remains between the last look at a file and its replacement: a change saved just then
  is lost. Another, while the files of a new install are flushed to the disk: a change that keeps a
  file's size is then noted as Slatty's.
- A repair cannot count beforehand the copy of a changed file of the right size, as only reading it
  tells that it changed. If the disk fills on that copy, the repair stops there.
- On Windows, making a link needs a right most people lack: a link put in place of a game's file
  cannot be copied there, so the file is not replaced and the operation stops.
- Epic's install file (`epic/<id>.json`) keeps format 1, as nothing changed in it, but a newer one
  is recognised, and the stricter of the two files decides, as ADR-0045 asks.
- The database's reading entry by entry, which ADR-0045 leaves to the first milestone that needs it,
  is not built: this decision needed no new kind of row.
