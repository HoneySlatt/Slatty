#!/usr/bin/env bash
# Reports the new versions of Rust, of the crates and of the flake's inputs, in Markdown on standard
# output (ADR-0047). It changes nothing: neither Cargo.lock nor flake.lock.
#
#     nix develop --no-update-lock-file --command scripts/new-versions.sh
#
# It runs in the Nix development shell, whose Rust is the one it compares. The first line sums the
# report up: .github/workflows/new-versions.yml, which runs it each month, sends that line as a
# notification. It needs network access, and stops with an error rather than report half: an
# answer it does not recognise must not read as "nothing new".
set -euo pipefail
cd "$(dirname "$0")/.."

fail() {
  echo "new-versions: $*" >&2
  exit 1
}

# Rust: the stable release, the flake's and the minimum the workspace declares.
rust_stable=$(curl -sSf --retry 3 https://static.rust-lang.org/dist/channel-rust-stable.toml |
  sed -n '/^\[pkg\.rust\]$/,/^version/ s/^version = "\([0-9.]*\) .*/\1/p')
[[ $rust_stable =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "no version in Rust's stable channel file"
rust_flake=$(rustc --version | cut -d ' ' -f 2)
rust_minimum=$(sed -n 's/^rust-version = "\(.*\)"$/\1/p' Cargo.toml)
[[ -n $rust_minimum ]] || fail "no rust-version in Cargo.toml"

# The crates: what `cargo update` would do, and with --verbose the newer versions it would not take.
# Cargo writes this for people, on standard error.
crates=$(cargo update --dry-run --verbose 2>&1) || fail "cargo update failed: $crates"
# One line per crate: a verb, the crate, its version and sometimes a note. Cargo writes "old -> new"
# only for a crate that loses one version and gains one; otherwise it lists each as removed or added.
lines=$(sed -nE 's/^ +([A-Z][a-z]+ [^ ]+ v[0-9].*)$/\1/p' <<< "$crates")
held=$(sed -nE '/^Unchanged | \(/s/^[A-Z][a-z]+ //p' <<< "$lines")
compatible=$(sed '/^Unchanged /d' <<< "$lines")
# Cargo says how many versions it would lock: any other count means that its wording changed.
announced=$(sed -nE 's/^ +Locking ([0-9]+) packages? .*/\1/p' <<< "$crates")
count() { sed '/^$/d' <<< "$1" | wc -l; }
[[ $(count "$(sed '/^Removing /d' <<< "$compatible")") == "$announced" ]] ||
  fail "cargo update's answer is not the one expected: $crates"

# The flake's inputs: each one's locked commit against its branch. An input that is not a branch on
# GitHub stops the script: it would need a comparison of its own.
# shellcheck disable=SC2016  # The ${…} are Nix's.
inputs=$(nix eval --raw --impure --expr '
  let
    lock = builtins.fromJSON (builtins.readFile ./flake.lock);
    line = name: node:
      let input = lock.nodes.${node}; in
      assert input.original.type == "github";
      "${name} ${input.original.owner}/${input.original.repo} ${input.original.ref} "
      + "${input.locked.rev} ${toString input.locked.lastModified}\n";
  in
  builtins.concatStringsSep "" (builtins.attrValues (builtins.mapAttrs line lock.nodes.root.inputs))
')
[[ -n $inputs ]] || fail "no input in flake.lock"
input_rows=""
input_summary=""
while read -r name repository branch locked modified; do
  latest=$(git ls-remote --exit-code "https://github.com/$repository" "refs/heads/$branch" | cut -f 1) ||
    fail "no answer from $repository for its branch $branch"
  day=$(date -u -d "@$modified" +%F)
  if [[ $latest == "$locked" ]]; then
    state="up to date"
  else
    state="behind, locked at a commit of $day"
  fi
  input_rows+="| \`$name\` | \`${locked:0:12}\`, $day | \`${latest:0:12}\` on \`$branch\` |"$'\n'
  input_summary+="; \`$name\` $state"
done <<< "$inputs"

commit=$(git rev-parse --short=12 HEAD)
cat <<REPORT
Rust $rust_stable is the stable release, the flake gives $rust_flake; $(count "$held") crates held behind a newer version, $announced compatible updates$input_summary.

Checked on $(date -u +%F) at commit $commit, by \`scripts/new-versions.sh\`. It only informs: each update stays a change of its own ([why](https://github.com/HoneySlatt/Slatty/blob/main/docs/adr/0047-a-monthly-report-of-new-versions.md)).

A comment here on the 1st of each month tells that this report was renewed. None that day: the run failed, or GitHub turned the schedule off, as it does after 60 days without activity in the repository. The [Actions tab](https://github.com/HoneySlatt/Slatty/actions/workflows/new-versions.yml) tells which, and turns it back on.

## Rust

| Stable release | The flake's | Minimum declared |
|---|---|---|
| [$rust_stable](https://github.com/rust-lang/rust/releases/tag/$rust_stable) | $rust_flake | $rust_minimum |

The flake's Rust comes from \`nixpkgs\`, and changes with it.

## Crates held behind a newer version

\`cargo update\` does not take these: a requirement in a \`Cargo.toml\`, Slatty's or another crate's, or the minimum Rust refuses them. Each line names the newest version that Rust $rust_minimum accepts, when there is one: a newer one still may be out. For a crate that only others bring in, it names compatible versions alone.

\`\`\`text
${held:-none}
\`\`\`

## Flake's inputs

| Input | Locked | Latest |
|---|---|---|
$input_rows
## Compatible updates

What \`cargo update\` would change in \`Cargo.lock\`, crates that others bring in included.

<details><summary>$announced versions</summary>

\`\`\`text
${compatible:-none}
\`\`\`

</details>
REPORT
