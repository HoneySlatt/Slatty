# Glossary

The terms this project defines, in alphabetical order. Each says what it means here, and links to
where it is decided or built.

**Bare tool.** What does a launcher's work with nothing around it: the same game started by
`umu-run` on the same Proton, or one plain download. A launcher's *own cost* is measured above it
([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Blank window.** A program that only clears its window and presents it, measured beside a screen
of reference; an interface's *own cost* is measured above it. uwui's, decided in SlimeEngine's
[ADR-0213](https://github.com/HoneySlatt/SlimeEngine/blob/main/docs/adr/0213-uwuis-reach-its-lead-its-themes-and-agents.md).

**Blind test.** Captures of Slatty and of other interfaces judged without knowing which is which,
by people who never saw Slatty, against a threshold written before the test
([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Build id.** Which build of a game is installed: GOG's build id for a Windows build from the content
system, `linux:<version>` for a Linux build from an offline installer
([ADR-0007](adr/0007-linux-builds-from-offline-installers.md)).

**Budget.** A figure the program must meet, such as the time before the library shows, with how it
is measured; the budgets make up the [quality bar](ROADMAP.md#quality-bar), and what was measured
is in [measurements.md](measurements.md).

**Card.** A game's cover in the library's grid, with its title and buttons over it while hovered;
its width is the cover size chosen in Settings.

**Copy at the size drawn.** A cover or key art made once at the size the window draws it, from which
the interface shows it ([ADR-0016](adr/0016-images-shown-from-files-at-the-size-drawn.md),
`app/src/scaled.rs`).

**Couch mode.** The interface's pages for a gamepad and a television or a Steam Deck, full screen,
with a focus of their own ([ADR-0018](adr/0018-a-couch-mode-of-its-own.md)).

**Declared action.** Something Slatty lets a person's own agent call, declared once with its
parameters and permission through uwui; read-only actions on local data come first
([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Fake profile.** A data, cache and configuration folder of made-up games and a made-up account,
used to run and measure the program without touching a person's own data
([testing.md](testing.md#the-application-at-10000-games)).

**Format (of a stored file).** The number a file Slatty keeps carries in its `format` field, raised
by any change to what it holds; 1 when absent. With `readable_from`, the oldest format that still
reads it rightly, it says whether an older build may read it without rewriting it
([ADR-0045](adr/0045-how-stored-formats-evolve.md)).

**Galaxy service.** Comet's dummy `GalaxyCommunication` Windows service, registered in a game's
prefix so that Galaxy SDK versions that look for it reach Comet
([ADR-0011](adr/0011-comet-supervised-beside-the-game.md)).

**Game id.** What names a game in Slatty: GOG's product id, `steam-<app id>`, `epic-<app name>`,
`local-<number>` for a game added by hand, `emu-<number>` for an emulated one; `store::of` tells
which ([ARCHITECTURE.md](ARCHITECTURE.md#rules-every-part-follows)).

**Home (of a game).** The home folder an isolated game sees instead of the person's, `homes/<id>`
([ADR-0009](adr/0009-isolation-through-umus-container.md)).

**Interrupted.** An install, update or offline installer stopped before its end (paused, failed, or
cut off by a close or a crash), shown above the library to be resumed or dropped.

**Isolation.** Running a game in umu's container with a home of its own and the tools read-only, so
that it sees nothing of the person's files and cannot change what other games run
([ADR-0009](adr/0009-isolation-through-umus-container.md)).

**Key art.** A game's wide background image, shown behind its page and on the couch mode's Home.

**Kept lists.** The games each tab lists, kept between messages until one that can change them
(`library::Lists`, `Message::keeps_lists`; [ADR-0017](adr/0017-only-the-rows-in-view-are-built.md)).

**List beside the library.** The list of every game's name and icon beside the grid, as in Steam
(`app/src/sidebar.rs`).

**Milestone.** A small, verifiable step of a stage, with its goal, what it delivers, when it is done
and how it is tested ([PLAN.md](PLAN.md)).

**Moments of play.** What a player waits through around a game: Play to the game's first frame,
installs and updates, downloads, Slatty's cost while the game runs. Slatty is measured against
Steam and Heroic on them ([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Offline installer.** GOG's installer of a whole game, a file to download and keep; Linux builds are
read from them file by file ([ADR-0007](adr/0007-linux-builds-from-offline-installers.md)).

**Optional piece.** A part of Slatty that a build can leave out whole, a Cargo feature built by
default: each reaches a third party that may break or close; the rest is native, always built
([ADR-0034](adr/0034-what-slatty-is-to-become.md)).

**Overview.** Per game, what the library's filters and cards read beside the game itself: its
achievement counts, whether it has cloud saves, its play time; cached per account
(`core/src/overview.rs`).

**Own cost.** What a program adds above the *bare tool* or the *blank window* doing the same: the
measure on which Slatty's lead over its rivals is set ([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Prefix.** The Wine folder a Windows game runs in, with its own `C:` drive, registry and saves.

**Person's storage.** A folder or a WebDAV server the person chooses, through which the saves and
play time of games without a store's cloud follow between devices (Stage 8,
[ADR-0034](adr/0034-what-slatty-is-to-become.md)).

**Poster mode.** The couch mode showing one still picture of the game in focus when nothing is
touched; it never changes by itself, so that nothing wakes at rest ([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Probe.** Code built into the interface only for measuring it (the `probe` feature of
`slatty-gui`): it logs when the library and its covers show, each frame and each view, and
scrolls or opens pages by itself, for `slatty-measure`
([testing.md](testing.md#the-probe)).

**Proton build.** A build of Proton (GE-Proton, Proton-CachyOS, UMU-Proton) that Slatty downloads
into a folder of its own, followed through `<project>-latest`
([ADR-0010](adr/0010-proton-builds-downloaded-by-slatty.md)).

**Pure models.** The layer beside `slatty-core` that holds the interface's rules (the library's
lists, sorting, filters, the wording shown) as plain functions and data, free of any framework;
the interface's state on uwui reads them (Stage 5,
[ADR-0034](adr/0034-what-slatty-is-to-become.md)). They own no work: long operations, such as the
queue, are the core's ([ADR-0038](adr/0038-long-operations-owned-by-the-core.md)).

**Quality bar.** The programs Slatty is weighed against, and its budgets
([ROADMAP.md](ROADMAP.md#quality-bar)).

**Queue.** The downloads waiting their turn, in an order the person sets by dragging, kept across
restarts.

**Screen of reference.** One of the screens uwui measures itself on, never changed to suit a
benchmark; Slatty's library at 10,000 games is one
([uwui's quality bar](https://github.com/HoneySlatt/uwui/blob/main/docs/ROADMAP.md#screens-of-reference)).

**Session.** A game's run, from its start until its last process ends, followed by a supervisor;
its length is the play time reported
([ADR-0008](adr/0008-sessions-followed-by-a-subreaper-supervisor.md)).

**Shelf.** A part of the library the toolbar picks: all, installed, favorites, hidden.

**Stage.** A step of the roadmap, with its goal and its exit criterion ([ROADMAP.md](ROADMAP.md)).

**Supervisor.** The copy of Slatty's own binary that starts a game and follows its session until no
descendant is left ([ADR-0008](adr/0008-sessions-followed-by-a-subreaper-supervisor.md)).

**Test of signature.** A check that judges shown applications on uwui among others cannot tell, by
their look, which share uwui ([ADR-0036](adr/0036-slattys-bar-against-the-market.md)).

**Twin.** A Steam game that is also a GOG game the person owns; the library shows them as one
([ADR-0013](adr/0013-steam-read-from-its-files-played-through-its-client.md)).

**uwui.** The owner's interface framework, called slime-ui in ADRs before 0030.
[SlimeEngine](https://github.com/HoneySlatt/SlimeEngine) and [its own repository](https://github.com/HoneySlatt/uwui)
build it; Slatty's interface moves to it at Stage 5
([ADR-0030](adr/0030-ported-second-onto-uwui.md)).
