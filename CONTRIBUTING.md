# Contributing

Reclamation Labs welcomes focused, reproducible improvements to Browser Transport.

## Before proposing a change

Discuss changes of behavior against [the requirements](docs/requirements.md). Knowledge of any particular game does not belong here: the transport carries bytes and does not read them.

Propose one coherent change per pull request. Explain the problem, the affected requirement, the tests and any effect on existing clients. A change of what travels needs a change of [docs/protocol.md](docs/protocol.md), whose byte examples are checked by a test; one that an existing client would misread needs a new version in the path. A new queue needs a limit, stated in [docs/design.md](docs/design.md). A new dependency needs a reason and a permissive license. The browser client has no dependencies and stays that way.

Do not submit code, assets or data you lack permission to distribute. Do not submit code taken from, or modeled on the source of, projects under other licenses, such as existing game servers, clients and gateways. Disclose relevant third-party sources and applicable obligations. Use invented names in tests and examples.

## Contribution rights

By submitting a contribution for inclusion in Browser Transport, you agree to license that contribution under the repository's MIT License, unless the maintainers expressly agree to different terms in writing. Submit only material you have the right to provide on those terms; disclose third-party material, applicable licenses and relevant provenance. Contributors retain their copyright unless a separate valid agreement provides otherwise. The project does not obtain an automatic right to relicense another contributor's work on proprietary terms merely by accepting an MIT contribution. Do not include confidential material in an issue or pull request.

## Local validation

Use Rust 1.100.0 with rustfmt and Clippy installed. The tests also use Python.

    cargo +1.100.0 fmt --all -- --check
    cargo +1.100.0 clippy --locked --all-targets -- -D warnings
    cargo +1.100.0 test --locked
    cargo +1.100.0 test --locked --release

With Node 22 or newer and Chrome or Edge installed, or Firefox with geckodriver, also run the browser tests. They start headless browsers with a temporary profile and stop only those:

    cargo +1.100.0 test --locked --test browser -- --ignored b6_chrome
    cargo +1.100.0 test --locked --test browser -- --ignored b6_edge
    cargo +1.100.0 test --locked --test browser -- --ignored b6_firefox

With TypeScript 6 somewhere on the computer, check the types of the client:

    node tests/types/check.mjs path/to/typescript/lib/tsc.js

Tests must not depend on luck. Do not prove anything by waiting a fixed time: wait for an event, with a limit. Random input has a fixed seed. Tests bind loopback addresses with port 0 only, and never touch the system's certificates, firewall or browser profiles.

Use concise, descriptive commit messages. Report security issues through the private channel described in SECURITY.md, not a public pull request. Never include credentials, private records, machine-specific paths or production logs.
