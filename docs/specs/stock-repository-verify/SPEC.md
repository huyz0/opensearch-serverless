# A member answers snapshot repository verification

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md). Once a Rust member joins a stock cluster, `PUT /_snapshot/<repo>` (verification on, the default) and `POST /_snapshot/<repo>/_verify` answered 500 `repository_verification_exception`: the cluster manager sends `internal:admin/repository/verify` to every cluster-manager-eligible and data node, and the member answered `ActionNotFound`. The switch (`docs/specs/stock-switch`) had to register its repository with `?verify=false`.

## Decision

The options brief is `/mnt/project-files/stock-mode/m3-repository-verify-options.md` in the project files; two independent reviews agreed on every question.

- **Read only.** Java's node writes `tests-<seed>/data-<nodeId>.dat` and reads `master.dat`. The member reads `tests-<seed>/master.dat` and compares it with the seed; for a `readonly` repository it reads `index.latest`, a missing one counting as verified. It never writes into the user's repository and never LISTs. A member only ever reads a repository (it restores from it), so a read is what it needs to work.
- **Only what the member is set up to read is checked.** A repository whose location is outside the member's readable roots (`OSS_STOCK_REPO_ROOTS` for `fs`, the configured bucket for `s3`), of a type it does not read, encrypted, a `system_repository`, or using `prefix_mode_verification`, is answered empty with a log line: it could never be restored onto this member, so failing the registration would only block the user. One the member is set up to read but cannot read fails with Java's messages and exception (`repository_verification_exception`, the node named), so a broken mount is found when it is registered.
- **Its own lane:** two workers and a queue of 64, apart from the write and broadcast lanes; every store read runs under a 30 s deadline on its own thread, and while four reads run (hung ones included) a check that would read fails at once rather than starting another thread; what needs no read (a repository the member does not read, a bad token) is still answered. A failure names the store as Java does: the `fs` location or the `s3` bucket, then the key prefix.
- **`base_path`:** Java 3.10's `fs` repository honours `settings.base_path` (relative, no `..`); the member's reader ignored it. It is read now, for verification and for restores alike, and an export writes under it too (the native registration refuses an `fs` `base_path`, so no export record carries one today).
- No switch: the old behaviour is a 500 for every registration, which has no user.

## Acceptance criteria

- AC-1: a member set up to read a repository verifies it when `master.dat` holds the seed, including under a `base_path`; a different seed, a missing `master.dat` and an unreadable store fail with Java's messages.
- AC-2: a repository outside the member's roots, of another type, encrypted, a system repository or using prefix-mode verification is answered without a check; a read-only repository is read at `index.latest`, missing or present, and never at `master.dat`.
- AC-3: the handler answers empty for a verified or unchecked repository, 107 `[name] missing` for one the applied state does not register, and 120 with its `repository` field for a failure; a malformed request is an illegal argument.
- AC-4: `RepositoryException` (82), `RepositoryMissingException` (107) and `RepositoryVerificationException` (120) are written with their `repository` field, taken from the `[name] ` the message begins with as Java's constructor puts it there, and read Java's recordings to that name.
- AC-5: a store that never answers fails its check at the deadline; while four reads run a check that reads fails at once and one that reads nothing is answered; once the reads end they give their places back.
- AC-7: an `fs` repository opened for a restore or a verification is read under its `base_path`, and one naming `..` is refused.
- AC-6: in the stock rig with one member, an `fs` repository inside the member's root and one outside it register with verification on and `_verify` answers 200 naming every node, the member among them; so does a read-only registration. The switch's snapshot rig registers its repository without `?verify=false`.

## Not in this slice

- The member reads but never writes the test files, so a repository it can read but not write passes here; the member never writes a repository, so this matches what it does.
- An `s3` repository is coded through the stock restore's source but not run in the rig.
- A failed check is not retried; Java retries nothing either.
