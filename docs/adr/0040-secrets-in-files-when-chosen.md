# 0040. Secrets in files of their own, when the person chooses it

- Status: Accepted; amends 0004 (a second place for secrets, chosen by the person)
- Date: 2026-12-12

## Context

[0004](0004-tokens-only-in-the-system-keyring.md) keeps tokens and keys only in the system
keyring. On a Steam Deck, the session starts without a password, so GNOME Keyring starts locked,
and Game Mode has no window in which its password could be asked: the prompter fails with "cannot
open display", the read fails with "prompt dismissed". Every feature that needs the GOG session
failed in Game Mode (play time, achievements through Comet, cloud saves, updates), while all of
them worked in Desktop Mode once the keyring was unlocked there. The owner found it on a Deck and
checked the journal; a throwaway gnome-keyring locked with no prompter reproduces it.

## Decision

**A switch, off until turned on: Settings → Privacy → Sign-in without the keyring.** It moves the
GOG sessions, the Epic session and the API keys out of the keyring into `<data>/secrets`, one file
per secret named after its keyring entry (`gog-<user id>`, `epic-<account id>`, `key-<name>`),
the folder 0700 and each file 0600 from the moment it exists, written staged then renamed.
Turning it off moves them back and deletes the folder.

**The folder's existence is the choice.** `credentials` reads and writes the files once the folder
exists, the keyring otherwise, so the window, the command line and a game's supervisor always agree
without a setting to read. Kept in files, the keyring is not opened at all.

**A move changes nothing unless it can finish.** It holds every session's refresh lock, reads every
secret first, writes the files in a staging folder renamed into place, and only then deletes the
keyring's copies (back: writes the keyring, then renames the folder away before deleting it). A
keyring that cannot be read or written, as Game Mode's, refuses the move either way, and the
interface says to turn it on in Desktop Mode.

## Alternatives considered

- **An empty password on the keyring, on the system's side**: no code, but every secret of the
  computer's keyring would be stored unencrypted, not only Slatty's, and nothing would change for
  other people's Decks.
- **Showing the keyring's prompt in Game Mode**: gamescope shows the focused game's window, not a
  prompter started by the bus; the password would be typed on the screen's keyboard at every start.
  Not reliable.
- **Files of Slatty's own, encrypted**: the key would have to be readable by the same user, as
  0004 found; it protects nothing the 0600 files do not.

## Consequences

- With the switch on, any program running as the person, and anyone who can read the disk, can read
  the sessions and keys, as with Heroic or Lutris. SECURITY.md says so; the switch says so.
- Tests never move the real keyring's secrets: the move is tested against a fake keyring, and the
  interface's test only checks what the switch shows.
- On Windows the files take the access of the user's profile; the switch is meant for Linux
  sessions without an unlockable keyring.
