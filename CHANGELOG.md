# Changelog

All notable changes to `fleetwire` are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the crate follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Release process

- `fleetwire-cost` is no longer `publish = false`; its first version, 0.1.0, is published to
  crates.io on its own, depending on `fleetwire` 0.3.0. Its first version is published by hand with
  a token limited to that crate, because crates.io trusted publishing is added to a crate that
  already exists. The release workflow still publishes `fleetwire` only.

## [0.3.0] - 2026-12-08

No change to the `fleetwire` library's source or public API since 0.2.1. Its version moves to
0.3.0 with the release that adds `fleetwire-cost`, a new crate in this workspace that refuses a
paid call before it is sent. `fleetwire-cost` keeps its own version, 0.1.0, and is not published
to crates.io (`publish = false`).

### Security

- The repository's lock file moves `serde_json` to 1.0.157 for RUSTSEC-2026-0649 (deserializing
  `RawValue` from a `Map` skips JSON validation) and RUSTSEC-2026-0650 (parsing a `Value` from
  untrusted input can overflow the stack). This crate does not use `RawValue`. It does parse
  server responses into `serde_json::Value`; whether RUSTSEC-2026-0650 can be reached through that
  path was not tested. A project that depends on fleetwire resolves `serde_json` in its own lock
  file.

### Added

- `fleetwire-cost` (`crates/fleetwire-cost`): Tesla's usage-based price table as published (Data
  500 requests per $1, Commands 1,000 per $1, Wakes 50 per $1, Streaming signals 150,000 per $1,
  and the $10 monthly discount), each value with its source page and the date it was read
  (2026-11-28) in the doc comments. `Microdollars` is an integer amount so that sums are exact; a
  Data request costs exactly 2,000 microdollars ($0.002). `cost_of_units`, `cost_of_pricing` and
  `cost_of_request` price a call before it is sent: a request that is not charged costs zero, a
  Data rate that disagrees with the table is `RateMismatch`, and an unknown pricing category is an
  error, never zero.
- `fleetwire_cost::DailyLimitGuard` refuses a paid call before it is sent when it would take the
  day's total above a limit, so a refused call sends nothing. A total exactly at the limit is
  allowed. `check_daily_limit` is the same decision as a pure function. The day comes from the
  caller as a `DayKey`; the crate never reads the system clock. A later day starts a new total.
  Unknown pricing and a rate mismatch are refused, never treated as free; a call that is not
  charged passes even over the limit. A guard is not `Clone`, so two copies cannot spend the same
  day's limit twice, and a `GuardError` says whether the call was refused before sending or failed
  after its cost was counted.
- A ledger file that carries the day's total across runs. `save_ledger` writes the record to a new
  file in the same directory, flushes it, renames it over the old one and (on Unix) flushes the
  directory, so a crash leaves the previous record or the complete new one. `load_ledger` accepts
  only one complete record and reports anything else as corrupt rather than as nothing spent.
  `DailyLimitGuard::resume` and `entry` move the total to and from the ledger. A save skips a
  temporary file name left behind by a crashed run and tries the next, up to 32 names.
- `daily_limit`, an example in the `fleetwire-cost` crate (`crates/fleetwire-cost/examples/`): drives the real client through `fleetwire_cost::DailyLimitGuard`
  against a mock Fleet API on a loopback port. A limit with room for two billed requests lets two
  through, refuses the third before it is sent (the mock server records no request for it), lets a
  free call through, and refuses again after the total is saved to a ledger file and read back by a
  new guard. It needs no account or token, exits non-zero if one of its 19 claims stops holding,
  and CI runs it with the other examples that need no account.
- `scripts/check_invariants.py` gains an `issue-forms` gate: every issue form opens with a warning
  against pasting tokens, VINs and coordinates, carries a `labels:` line and keeps its names and
  labels in plain English; the issue chooser keeps blank issues off and links private
  vulnerability reporting, and `SECURITY.md` carries the same link.

### Changed

- CI actions pinned to newer commits: `EmbarkStudios/cargo-deny-action` 2.1.4 and
  `github/codeql-action/upload-sarif` 4.39.5.

## [0.2.1] - 2026-11-26

No change to the library's public API. One error is classified differently (see Fixed).

### Security

- The repository's lock file moves `url` to 2.5.9 for RUSTSEC-2026-0592 (stack overflow in
  `Url::origin()` on nested `blob:` URLs). This crate does not call `Url::origin()`. A project
  that depends on fleetwire resolves `url` in its own lock file.

### Release process

- Published from CI by crates.io trusted publishing: the release job exchanges its OIDC token for a
  short-lived publish token and no longer reads a stored registry token. The job that can request
  that token runs only the exchange and `cargo publish`; the tests and the semver check run in a
  job without it.
- `cargo-semver-checks` compares the public API with the newest release on crates.io, in CI and
  again in the release job before publishing.

### Added

- `examples/offline_demo`: drives the real client against a mock Fleet API on a loopback port and
  checks 23 claims against what the server received. It shows a sleeping car's billed call being
  skipped, a billed request not being sent again after a 401 or a 408, a token with a command
  scope being refused before anything is sent, a region answer that names another server not
  being adopted, and an error body being scrubbed. It needs no token and exits non-zero if a
  claim stops holding.
- `examples/guarded_vehicle_data` says what a call spent, and `examples/pricing_table` says that
  its prices are the request types' own values and not a live tariff.
- `scripts/check_invariants.py`: invariant gates (GET only, exactly two billed endpoints, no default
  retry, one HTTP agent with redirects and proxies off, no `Debug` on secret-holding types, sealed
  endpoint trait, English comments, error-message style, no `unsafe`, dependency budget), each with
  a self-test that plants the violation. CI runs them in a new `invariants` job, together with the
  two examples that need no account.
- `fuzz/`: four `cargo fuzz` targets for the code that reads untrusted bytes (redaction, response
  decoding, the unverified scope check, the region URL check and `Retry-After`), with a weekly
  smoke run in CI. Their entry points are in `fleetwire::fuzz`, which exists only under
  `--cfg fuzzing` and is not part of the public API.
- `docs/architecture.md`, `docs/safety-boundaries.md` and `docs/how-this-is-built.md`.
- `AGENTS.md`, `REVIEW.md`, `scripts/risk_tier.py` and `.claude/`: the instructions, review standard
  and hooks coding agents work under in this repository.
- `README.ko.md`: a Korean summary.

### Fixed

- A body read that timed out a moment before the request deadline was reported as a generic I/O
  error. It is now reported as a timeout. Only the message changes; the retry and billing judgments
  were already the same for both.

### Changed

- Source comments and test failure messages are now in English throughout, and comments that
  still described the earlier HTTP stack were corrected.
- `examples/list_vehicles` and `examples/guarded_vehicle_data` name both missing environment
  variables in one message. The "If it fails" table quotes the full error text.
- The crate README no longer says that all sixteen endpoints were verified against live
  responses: it says which were exercised, and that a response is strongly typed only where a
  real one was observed.
- The repository README explains what the crate refuses to do and where each refusal is tested.
- The comment on `GetRegion::required_scopes` now says which accepted scopes were measured and
  which were not. The scope expression itself is unchanged.

## [0.2.0] - 2026-11-15

No change to the library's API or behaviour since 0.1.0; this release adds examples and documentation.

### Added

- `examples/pricing_table`: prints which of the sixteen endpoints are billed, with each path and its
  required scopes, read from the request types. Needs no token and makes no request.
- `examples/guarded_vehicle_data`: reads the battery level through `Client::send_guarded`, which skips
  the billed `vehicle_data` call when the car is not online.

### Documentation

- The README lists more of what the code guarantees (redaction, VIN checks, the region host allowlist,
  no `unsafe`), shows the `pricing_table` output, and adds a "Free calls" section with an example.
- A CI badge in the repository README.

## [0.1.0] - 2026-11-12

First public version of the read-only client.

### Added

- `Client` with four entry points: `send`, `send_guarded`, `send_metered` and `send_raw`.
- Sixteen GET endpoints verified against live responses (12 vehicle, 4 user), each tagged with its
  `Pricing`; the two billed ones are never retried or re-sent by the recovery paths.
- `TokenManager`: owner-only token storage, refresh-token rotation persisted before returning, and
  refreshes collapsed within and across processes.
- `examples/list_vehicles`, and a quick start in the README.
