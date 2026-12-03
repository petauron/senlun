# Changelog

## [0.5.0](https://github.com/petauron/senlun/compare/senlun-agent-v0.4.0...senlun-agent-v0.5.0) (2026-12-03)


### ⚠ BREAKING CHANGES

* second-pass codebase, dependency, CI, doc, and test simplification ([#434](https://github.com/petauron/senlun/issues/434))
* remove third-party themes, legacy migrations, dead compat code, and redundant tests ([#430](https://github.com/petauron/senlun/issues/430))
* The dedicated node-to-node probe APIs are removed. Regular Agent reporting and configurable probes retain their existing APIs.

### Features

* remove node-to-node probes ([#425](https://github.com/petauron/senlun/issues/425)) ([d09bc84](https://github.com/petauron/senlun/commit/d09bc84e0928f2425977fa6fe8e3d6b08d46b890)), closes [#424](https://github.com/petauron/senlun/issues/424)
* remove third-party themes, legacy migrations, dead compat code, and redundant tests ([#430](https://github.com/petauron/senlun/issues/430)) ([38668fb](https://github.com/petauron/senlun/commit/38668fb62b976930c78459c2e19ce7c006c3c027)), closes [#429](https://github.com/petauron/senlun/issues/429)


### Code Refactoring

* second-pass codebase, dependency, CI, doc, and test simplification ([#434](https://github.com/petauron/senlun/issues/434)) ([6519f62](https://github.com/petauron/senlun/commit/6519f628077e8c4393770156771ea0e43909157b)), closes [#433](https://github.com/petauron/senlun/issues/433)

## [0.4.0](https://github.com/petauron/senlun/compare/senlun-agent-v0.3.0...senlun-agent-v0.4.0) (2026-12-02)


### Features

* add peer probe history and shared detail ranges ([#422](https://github.com/petauron/senlun/issues/422)) ([f84ada9](https://github.com/petauron/senlun/commit/f84ada934f42b337a068686e8654808a61b7094b)), closes [#421](https://github.com/petauron/senlun/issues/421)

## [0.3.0](https://github.com/petauron/senlun/compare/senlun-agent-v0.2.4...senlun-agent-v0.3.0) (2026-12-02)


### Features

* **release:** package the independent Senlun Agent release ([8fed987](https://github.com/petauron/senlun/commit/8fed9879bd7dd47ad811e3921fbe7301114d1ee4))


### Bug Fixes

* **agent:** require google probe signal before reporting google unlock normal ([#420](https://github.com/petauron/senlun/issues/420)) ([75f1518](https://github.com/petauron/senlun/commit/75f15188d833e2d0f9bcb123333223dba9092fec)), closes [#301](https://github.com/petauron/senlun/issues/301)

## [0.2.4](https://github.com/petauron/senlun/compare/senlun-agent-v0.2.3...senlun-agent-v0.2.4) (2026-11-30)


### Performance Improvements

* reduce agent uploads and reuse peer directories ([#397](https://github.com/petauron/senlun/issues/397)) ([5195216](https://github.com/petauron/senlun/commit/519521666b48806420c064c2f6dbf85ecefd5129)), closes [#391](https://github.com/petauron/senlun/issues/391)

## [0.2.3](https://github.com/petauron/senlun/compare/senlun-agent-v0.2.2...senlun-agent-v0.2.3) (2026-11-30)


### Performance Improvements

* **agent:** avoid duplicate unix statvfs, cache static host metadata, and drain small ACKs ([#380](https://github.com/petauron/senlun/issues/380)) ([4e70a83](https://github.com/petauron/senlun/commit/4e70a83e73027dae5788e16c3f277bbbf58265a5)), closes [#378](https://github.com/petauron/senlun/issues/378)

## [0.2.2](https://github.com/petauron/senlun/compare/senlun-agent-v0.2.1...senlun-agent-v0.2.2) (2026-11-29)


### Bug Fixes

* **agent:** cache return-route availability, verify egress in Rust, and match Service parser rules ([#349](https://github.com/petauron/senlun/issues/349)) ([3125b03](https://github.com/petauron/senlun/commit/3125b032913171618f593e739b40d97b8efac8c3))
* **agent:** enforce monotonic v1 task leases and server-anchored report timestamps ([#345](https://github.com/petauron/senlun/issues/345)) ([3e0fe2f](https://github.com/petauron/senlun/commit/3e0fe2f091e4a4a9a2666cfa841aec5bc2ad9f05))
* **agent:** enforce shared TCP probe deadline and clamp probe latencies ([#338](https://github.com/petauron/senlun/issues/338)) ([6101232](https://github.com/petauron/senlun/commit/6101232efb94b7bf16c2a9209358226907491a2e))
* **agent:** harden netflix/tiktok unlock parsing and short-lived pid scans ([#347](https://github.com/petauron/senlun/issues/347)) ([bc39fd1](https://github.com/petauron/senlun/commit/bc39fd1de673f90f3b4046d0d631444bfdaf8bd3))
* **agent:** isolate and clean up return-route child process group ([#350](https://github.com/petauron/senlun/issues/350)) ([7067df9](https://github.com/petauron/senlun/commit/7067df9af885b096cfb5b5539d247ee4162f53e4))
* **agent:** isolate blocking host collection and clamp snapshot bounds ([#346](https://github.com/petauron/senlun/issues/346)) ([0730f31](https://github.com/petauron/senlun/commit/0730f311e7c438483f613a9b1f1f38dbe08bf93c))
* **agent:** recover valid sibling probe samples after atomic batch rejection ([#344](https://github.com/petauron/senlun/issues/344)) ([71f9d75](https://github.com/petauron/senlun/commit/71f9d753e4e28942e92317353113e8dab78ec289))
* **agent:** stop peer latency worker on HTTP 401 and log bounded failures ([#348](https://github.com/petauron/senlun/issues/348)) ([5f7885a](https://github.com/petauron/senlun/commit/5f7885a2639b95e5d9f1f54373486acd3774f1e9))

## [0.2.1](https://github.com/petauron/senlun/compare/senlun-agent-v0.2.0...senlun-agent-v0.2.1) (2026-11-24)


### Bug Fixes

* **auth:** move password hashing out of SQLite write locks and optimize CI/release builds ([#294](https://github.com/petauron/senlun/issues/294)) ([e6c584c](https://github.com/petauron/senlun/commit/e6c584cf3495e309ee0eb7d983a290b239a18376))

## [0.2.0](https://github.com/petauron/senlun/compare/senlun-agent-v0.1.1...senlun-agent-v0.2.0) (2026-11-22)


### Features

* add directional node-to-node latency monitoring ([#262](https://github.com/petauron/senlun/issues/262)) ([a7147d6](https://github.com/petauron/senlun/commit/a7147d6669223539efa428399ae0dd513add104d))


### Bug Fixes

* **deps:** bump the cargo-minor-patch group with 4 updates ([#278](https://github.com/petauron/senlun/issues/278)) ([0ba22d6](https://github.com/petauron/senlun/commit/0ba22d67f35b343e245d14d4c901190bfd3011b4))
* **deps:** update url to 2.5.9 for RUSTSEC-2026-0592 ([#289](https://github.com/petauron/senlun/issues/289)) ([1c9e19d](https://github.com/petauron/senlun/commit/1c9e19d177e79ccac6b62ac680a65a937a87d5f0))
* remove display expiry, skip IPv6 TikTok unlock probe, and trim normal Google hint ([#287](https://github.com/petauron/senlun/issues/287)) ([496a67e](https://github.com/petauron/senlun/commit/496a67ee7e1dbe16a02984353720890b4eb96650))

## [0.1.1](https://github.com/petauron/senlun/compare/senlun-agent-v0.1.0...senlun-agent-v0.1.1) (2026-11-22)


### Bug Fixes

* **agent:** improve IP unlock and Google China-redirect probes ([#272](https://github.com/petauron/senlun/issues/272)) ([933bfeb](https://github.com/petauron/senlun/commit/933bfebc99e86e3233d312402afc8ebe4cebd76e))

## [0.1.0](https://github.com/petauron/senlun/compare/senlun-agent-v0.1.0-alpha.70...senlun-agent-v0.1.0) (2026-11-21)


### Features

* add on-demand IP unlock and Google region checks ([#265](https://github.com/petauron/senlun/issues/265)) ([40b8c7d](https://github.com/petauron/senlun/commit/40b8c7db1bcec8fed3a261c77f245d37076d4a8c))


### Miscellaneous Chores

* **release:** graduate Senlun from alpha to 0.1.0 ([#268](https://github.com/petauron/senlun/issues/268)) ([a2dec0d](https://github.com/petauron/senlun/commit/a2dec0d023178996fcc6789152ce9e0df69de16d)), closes [#267](https://github.com/petauron/senlun/issues/267)

## [0.1.0-alpha.70](https://github.com/petauron/senlun/compare/senlun-agent-v0.1.0-alpha.69...senlun-agent-v0.1.0-alpha.70) (2026-11-16)


### Bug Fixes

* narrow agent build dependency tracking ([62573ea](https://github.com/petauron/senlun/commit/62573ea89902a61860d0b98a689d2e44483a6f99)), closes [#244](https://github.com/petauron/senlun/issues/244)

## [0.1.0-alpha.69](https://github.com/petauron/senlun/compare/senlun-agent-v0.1.0-alpha.68...senlun-agent-v0.1.0-alpha.69) (2026-11-16)


### Features

* version Senlun Agent independently ([1e23680](https://github.com/petauron/senlun/commit/1e236801595a4f02a46e2d8c74f84f884215ddd3))
