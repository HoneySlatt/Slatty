# 0043. A new machine for the high tier; the old figures kept as history

- Status: Accepted; amends [0024](0024-hardware-tiers-and-the-budgets-of-the-whole-loop.md) (the
  high tier's machine) and [0031](0031-iceds-figures-measured-again-during-the-pause.md) (Iced
  measured again on the new machine before the port)
- Date: 2026-12-18

## Context

[ADR-0024](0024-hardware-tiers-and-the-budgets-of-the-whole-loop.md) makes the owner's machine the
high tier. Until 2026-12-18 that machine was a Ryzen 7 5800X with a Radeon RX 6900 XT, and every
figure in [measurements.md](../measurements.md) was taken on it.
[ADR-0031](0031-iceds-figures-measured-again-during-the-pause.md) makes Iced's figures, taken by
`slatty-measure`, the bar that Slatty's port onto uwui must reach.

On 2026-12-18 the owner replaced that machine. The new one:

- Ryzen 7 7800X3D, 8 cores, 16 threads, up to 5.05 GHz;
- Radeon RX 9070 XT, RDNA 4, 16 GB;
- 32 GB of memory, its speed not yet read;
- the same NVMe drives, moved over: a WD Blue SN570 of 1 TB, which holds `/home` and the builds,
  and a Crucial P3 of 2 TB;
- the same display, 3840×2160 at 240 Hz, scale 1.5.

The old machine is no longer at hand: nothing can be measured on it again.

## Decision

**The owner's new desktop is the high tier.** The budgets on the high tier in
[ROADMAP.md](../ROADMAP.md#quality-bar) stay as they are: each is a target set by the owner, not a
figure taken from the old machine.

**The figures taken before 2026-12-18 stay in measurements.md as history.** They name the old
machine. A figure from the new machine is never compared with one from the old machine as if both
came from the same one: any comparison, before and after a change, is taken on a single machine.

**Iced's figures are measured again on the new machine before the port.** At the resumption,
before any change of Stage 5, `slatty-measure` runs on the new high tier as M5.0 ran it: twice,
10 runs a series, from a commit recorded in measurements.md. Those figures become the reference
the port is compared with. A window still opens on the owner's desktop only with their agreement,
each time.

## Alternatives considered

- **The old machine kept as the named high tier**: the figures already taken would stay the
  reference, but nobody could measure that machine again. The tier could no longer be checked,
  and the port would be compared with figures from another machine. Rejected by the owner.

## Consequences

- No figure has been measured on the new machine yet. Until one is, nothing says the high tier's
  budgets hold there, though the machine is faster on every count.
- The high tier is further above the lowest than before. The lowest tier's budgets are what keep
  modest machines in view; this decision does not change them.
- AMD stays the only GPU maker measured. RDNA 4 replaces RDNA 2 on the high tier; the Steam Deck,
  the middle tier, keeps RDNA 2 in view.
- SlimeEngine's planning quotes Slatty's figures from the old machine. It should take the new ones
  once they are measured; that change belongs to SlimeEngine's repository.
- The memory's speed is to be read and added to the ROADMAP's table of tiers.
