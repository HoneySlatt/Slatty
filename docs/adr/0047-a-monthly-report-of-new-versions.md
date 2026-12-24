# 0047. A monthly report of new versions, by a script of Slatty's own, in one GitHub issue

- Status: Accepted
- Date: 2026-12-24

## Context

[ADR-0041](0041-data-fixes-and-a-watch-during-the-pause.md) asks for a watch that tells of new
releases of Rust, of the crates and of the flake's inputs, and changes nothing by itself; its tool
was left to the owner. CI's weekly run tells of security advisories, unmaintained crates and yanked
versions only.

What there is to watch, on 2026-12-24:

- **Rust** comes from the flake's `nixpkgs` (1.98.1; the stable release is 1.100.1). There is no
  `rust-toolchain.toml`; the workspace declares a minimum of 1.90.
- **The crates**: 34 direct dependencies from crates.io. `cargo update` would lock 178 other
  versions in `Cargo.lock`, and 8 direct dependencies have a newer version it does not take.
- **The flake** has one input, `nixpkgs`, on the branch `nixos-unstable`, which moves several times
  a week.

The repository is public, and nobody watches it on GitHub: its owner is notified only of what is
assigned to them or mentions them. During the pause no update is taken, so a report is read, not
acted on at once.

## Decision

The owner chose the tool and the pace on 2026-12-24.

**A script of Slatty's own writes the report.** `scripts/new-versions.sh` compares Rust's stable
channel with the flake's Rust, asks Cargo what `cargo update` would and would not take
(`--dry-run --verbose`), and compares each input's locked commit with its branch. It uses Cargo, Nix,
git and curl, nothing new. It stops with an error when it does not recognise an answer, rather than
report that nothing is new: the versions it lists must be as many as Cargo announces.

**One GitHub issue holds it, once a month.** `.github/workflows/new-versions.yml` runs the script on
the 1st, rewrites the issue's description and adds a comment of one line. The issue is assigned to
the owner, so the comment notifies them. Once the issue is closed, the next report opens another.

**The right to write is kept from the tools.** The job that downloads and runs them has a token that
can only read the code. A second job, which runs GitHub's command line alone, may write issues and
nothing else.

## Alternatives considered

- **Dependabot**, built into GitHub: almost nothing to maintain, and release notes in each pull
  request. But it has no mode that only reports: it opens pull requests, up to five for each
  ecosystem by default, each running the whole CI, and pauses when they are ignored, as they would
  be during the pause. It [reads Rust's version](https://docs.github.com/en/code-security/reference/supply-chain-security/supported-ecosystems-and-repositories)
  only from a `rust-toolchain` file, which Slatty does not have. Rejected.
- **Renovate**: its [dashboard](https://docs.renovatebot.com/key-concepts/dashboard/) can list
  the updates in one issue and open a pull request only when asked, but for security fixes, which
  it opens at once. But the hosted application is a
  third party that [may write](https://docs.renovatebot.com/security-and-permissions/) the code, the
  pull requests and the workflows; its support of Nix is in beta, and Rust needs a rule of its own.
  Hosted by Slatty's CI instead, it is one more tool to configure and keep up to date. Rejected.
- **A report each week**: earlier news, but 52 notifications a year, nearly the same each time during
  the pause. **Each week, with a notification only for what matters**: the script would have to
  remember what it already told. Rejected for once a month; advisories still come each week.

## Consequences

- A release can wait a month before it is told. The script and the workflow run by hand at any time.
- The script reads what Cargo prints for people, which may change with a Cargo update: the run then
  fails, and GitHub notifies the owner as for any failed scheduled run.
- If Cargo stopped printing the crates it holds back, and nothing else changed, the report would
  show none and nothing would tell.
- Cargo names the newest version that the declared minimum of Rust accepts, not one that needs a
  newer Rust: the older the minimum, the more it hides. The report says so.
- GitHub stops scheduled workflows after 60 days without activity on a public repository, as it does
  CI's weekly run. During the pause this can happen: a 1st of the month without a comment means
  that the report failed or is off, and the issue says how to turn it back on.
- The GitHub Actions the workflows pin, and the fonts and icons Slatty ships, are not watched.
