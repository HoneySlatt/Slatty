# 0041. Data fixes and a watch for new versions during the pause; the foundations first at Stage 5

- Status: Accepted; amends [0025](0025-paused-after-m3-3-until-slime-ui.md) and
  [0030](0030-ported-second-onto-uwui.md) (four milestones run during the pause); amended by
  [0042](0042-epic-removed.md) (a fifth, which removes Epic's interface parts) and
  [0044](0044-launch-environment.md) (the launch environment editor during the pause)
- Date: 2026-12-13

## Context

On 2026-12-13 the owner asked whether Slatty is built to evolve easily, as hardware, software and
the features people expect change fast, and whether a milestone should start soon for it.

The [architecture audit of 2026-11-17](../audits/2026-11-17-architecture.md) had answered most of
it: sound where one file at a time protects the person's data, weaker where several things must
change together. Its open findings still hold on the code of 2026-12-13: the long operations live
in the interface's state ([ADR-0038](0038-long-operations-owned-by-the-core.md) decides their
move), errors carry English prose, the JSON formats have no version, the store routing is copied
into each front end, and most of the state's tests live in the Iced crate.

Three gaps the audit did not cover concern change itself:

- **The toolchain and dependencies fall behind.** The workspace declares Rust 1.90 while
  [Rust 1.100](https://blog.rust-lang.org/2026/11/12/Rust-1.100.0/) is out; its review waits for
  the resumption ([ADR-0039](0039-rust-toolchain-review-at-resumption.md)). chrono, Iced's and
  zbus's crates are unmaintained ([debt](../debt.md)).
- **Nothing tells of new versions.** The weekly CI run reports security advisories, not new
  releases of Rust, the crates or the flake's inputs.
- **Nothing checks GOG's services against the real ones.** They are reverse engineered, and GOG
  announced a new GOG Galaxy for 2027 ([ADR-0034](0034-what-slatty-is-to-become.md)); a change
  there would be found by a person using Slatty.

Two problems of data the audit found are in 0.2.0, which people use, and waited for the owner's
choice: game files the person changed are replaced or deleted without a copy, and a cloud file
sent again with the same content is downloaded again and its local copy backed up, at every sync.

The pause lets no milestone start ([ADR-0025](0025-paused-after-m3-3-until-slime-ui.md),
[ADR-0030](0030-ported-second-onto-uwui.md)), and ADR-0038 builds nothing before Stage 5. When
uwui's plan opens Slatty's port is not known.

## Decision

**Four milestones run during the pause, in this order.** They are numbered in Stage 5, as
[M5.0](0031-iceds-figures-measured-again-during-the-pause.md) was, because they prepare it. None
touches the interface: Iced still receives bug fixes only.

- **M5.1, a cloud file sent again with the same content.** A cloud file whose listed hash changed
  while its content is the local file's is recorded as in sync: no backup, no rewrite.
- **M5.2, the compatibility of stored formats decided.** An ADR, without code: how each stored
  file says its format, what an older build does with a newer file, the database copied before a
  migration, and how a person goes back to an older version.
- **M5.3, game files the person changed kept.** Repair, updates and uninstall no longer lose a
  file the person changed. The formats it touches follow M5.2's decision.
- **M5.4, a watch for new versions.** It tells of new releases of Rust, of the crates Slatty uses
  and of the flake's inputs. It only informs: it changes nothing by itself, and each update stays a
  change of its own, checked as any other.

Each one whose behaviour a person sees puts its choices to the owner before it is built.

**At Stage 5's start, the foundations come before the views.** Stage 5's first milestones, under
Iced, also hold: errors as data the front ends put into words, the store routing in the core, the
state's tests moved out of the Iced crate, and the toolchain reviewed
([ADR-0039](0039-rust-toolchain-review-at-resumption.md)) with chrono replaced. ADR-0038's long
operations stay as it decided. How these are split into milestones is planned with Stage 5.

**Checking GOG's services against the real ones is not decided here.** It needs a GOG account in
CI or on a schedule, which is a decision of its own; it is written as an idea in the PLAN.

## Alternatives considered

- **Nothing during the pause, everything at Stage 5's start**: the pause kept whole. But the two
  problems of data stay in the version people use, and the toolchain and dependencies fall
  further behind for a time nobody knows. Rejected.
- **All the foundations now**: errors as data, formats, store routing and ADR-0038's queue built
  during the pause, so that Stage 5 starts on a clean base. Against ADR-0038, which builds nothing
  before Stage 5, and part of it may be done twice once uwui's needs are known. Rejected.

## Consequences

- The pause has four written exceptions besides M3.3's check and M5.0; the
  [ROADMAP](../ROADMAP.md#4-stages) and the [PLAN](../PLAN.md) list them.
- The audit's findings 1, 2 and 5 are paid during the pause; findings 4, 6 and 7 and the toolchain
  at Stage 5's start ([debt](../debt.md)).
- M5.4 adds a tool or a scheduled check, chosen with the owner in that milestone.
- Stage 5's first milestones grow; they may be split when Stage 5 is planned.
