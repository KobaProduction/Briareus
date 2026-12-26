# Strict Rust checks before a local commit

Use the repository's versioned Git hooks: `git config --local core.hooksPath .githooks`.
Run `git config --show-origin --get core.hooksPath` in each worktree. The
setting is normally shared by linked worktrees; a checkout must actually
contain this hook version. Local hooks are not GitHub branch protection.

Pre-commit runs only local strict staged checks. It requires no full-suite
receipt and runs no runtime or aggregate tests. It rejects unstaged tracked
changes and non-ignored untracked files, and rechecks the index and working
tree when the lint finishes. Pre-push still requires the exact full-suite
receipt. Remote CI and the receipt format are unchanged. Passing pre-commit
does not approve a push or release.

* Every added or modified staged `.rs` file is checked, including test
  modules; renames are treated as additions. Removed files have no remaining
  body. Each staged Rust file is limited to 500 physical lines. No schema-1 exception, baseline or test relaxation is applied.
* Free functions, inherent/trait methods with bodies, and local functions use
  at most 20 physical lines from the opening through the closing brace,
  counting both braces, comments and blank lines inside. AST branch score
  must not exceed 15: each `if`, `match`, `for`, `while` or `loop` costs
  1 plus its containing control depth. Guarded match arms and short-circuit
  `&&`/`||` each add one. Maximum such nesting is 3. Count all signature
  inputs (including a receiver): maximum 5, with at most one explicit
  primitive `bool` argument. Macro token bodies are not expanded by syn;
  trait declarations without a body have no body metrics.
* Cyclomatic complexity is limited to 10 per function. Start at one and
  add one per if, while, for, try operator, short-circuit operator, match
  guard and match arm after the first. An unconditional loop adds no decision.
* Separately, actual Clippy runs on the staged Cargo package's compiled
  targets with all features and all targets. The isolated `.githooks/clippy.toml`
  sets cognitive complexity to 15 and type complexity to 150. `--force-warn` enables each
  diagnostic even if a source-level allow is present; its JSON warning in
  a staged source is a hard failure. Rust compilation or command failures
  also block the commit. This is compiler Clippy, not the AST score.
  Cargo conditions for other architectures, external macros, and code which
  Clippy itself does not lint are not claims of compiler-level coverage.
  The hook requires each staged file to appear as a target source or in
  the dep-info of an artifact reported by this Clippy invocation; an orphan
  file or an unresolvable path is a failure, not a pass. Aliased paths are
  normalized against the staged tree. Existing complexity warnings outside
  staged files are counted and reported, not used to reject this particular
  commit. An old violation in a **staged file** still blocks even when the
  offending lines did not change. The fixed cognitive threshold is checked
  even on config-only commits. None of this declares repository-wide debt
  resolved.
* The AST reads Git index blobs. Clippy builds a checkout of the staged tree
  with a private per-worktree alternate index and lock; no stash, branch
  switch or modification to the developer's checkout is used. Refuse an
  unmapped diagnostic, an ownerless Rust file or a changed index rather
  than reporting success. Packages must be buildable offline from locked
  dependencies. A new clone may need to provision its cache once.
* Briareus Linux pre-commit installs the kernel no-egress guard before
  invoking Cargo, including metadata discovery. The guard is built from the
  exact staged source with the locally provisioned Rust compiler, without
  invoking Cargo or a toolchain installer. Guard setup or missing offline
  dependencies fail the commit. The guarded commands also use locked,
  offline Cargo; no dependency fetch occurs at commit.
* Set an absolute external `CARGO_TARGET_DIR` on your approved build SSD,
  or let the guarded hook discover Cargo's managed build directory with
  `cargo metadata` and `jq`. Without an explicit target, bootstrap requires
  the managed Briareus SSD. The staged source snapshot is separate from
  build output. Warm runs reuse Cargo caches; initial compilation varies
  with owner size.

For twelve known shared Git source/test files, `shared/git` deliberately has no
tracked library lock. The local hook instead selects `briareus-git` itself as
the **primary** Clippy package under each tracked GitHub and GitLab
Cargo.lock. Both owner checks must compile the staged file as a primary target
or list it in that primary target's dep-info; compiling it as an incidental
dependency is not enough. The shared package has no declared or implicit Cargo
features. For each owner a temporary two-member workspace next to the staged
checkout uses the unchanged tracked owner lock and normal `--all-features`.
Locked metadata must preserve resolved dependencies and activated features;
only the shared crate's own supported test dependency edges are additional.
A changed feature set, missing lock,
unverified path or changed direct ownership fails closed.

`shared/git/tests/support/replay.rs` is checked separately under both tracked
provider locks. It is included by each provider's own library test target,
not by the shared Git package. Each primary provider check must produce
dependency coverage for the exact staged file; compiling `briareus-git` as a
dependency does not count. The check compiles the test targets without
running their replay fixtures.

`shared/git/owner_build.rs` is checked separately under each tracked provider lock.
Both primary provider builds must report their own custom-build artifact. On Unix
its reported executable must be the same file as the hash-named compiler output;
the exact output rule in its dep-info must list both `build.rs` and the shared
include. The staged wrapper must directly and unconditionally include that file.
An ordinary provider target, a dependency artifact or a different `.d` file cannot
supply this proof. Unsupported artifact layouts fail closed.
No standalone library lock is generated
and direct ordinary packages still use a single all-target/all-feature check.
Two provider resolutions cost more time and use the external SSD cache.

Run the opt-in local acceptance in an approved SSD cache:

```sh
cargo test --locked --offline --manifest-path scripts/quality-native/Cargo.toml \
  --test staged_hook -- --ignored --test-threads=1 --nocapture
```

Set the external `CARGO_TARGET_DIR` first. Disposable Git repos and their own
Cargo target go under that cache (or `BRIAREUS_STAGED_FIXTURES_DIR`). The tests
use real `git commit` with the actual strict executable as pre-commit; they
exercise the lint phase, not a fabricated aggregate release receipt.
