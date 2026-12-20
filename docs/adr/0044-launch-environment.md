# 0044. Global and per-game launch variables during the pause

- Status: Accepted. Amends [0030](0030-ported-second-onto-uwui.md) and
  [0041](0041-data-fixes-and-a-watch-during-the-pause.md) for this editor only.
- Date: 2026-12-20

## Context

Starting Slatty with variables in its environment affects the launcher and all its children.
Players need defaults and exceptions for individual games while the port to uwui waits.

## Decision

**One exception on Iced.** Settings and Game settings open the same editor. The draft belongs
to the interface state. The core validates, stores and applies the variables to games Slatty
starts. Steam keeps control of its launches.

**A local entry replaces a default.** A disabled local entry masks that default without erasing
the saved value. Removing it restores inheritance. Runner and isolation settings take priority.
The controller switch still adds its option to any saved Proton options.

**One atomic save per list.** Keep a versioned list in the existing settings table. Refuse
unreadable, unsupported or stale data instead of overwriting it. Older builds ignore the new
keys. Returning to this build restores their effect.

## Alternatives considered

- A shell command would require quoting rules and let pasted text run commands.
- Editing only the launcher environment would also change setup tools and other games.

## Consequences

Values are local, readable by the game and unsuitable for secrets. The editor moves with the
rest of the interface to uwui. Dedicated controls for individual tools remain in Stage 9.
