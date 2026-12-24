# Changelog

## [2.0.1](https://github.com/whizzzkid/scan-station/compare/v2.0.0...v2.0.1) (2026-12-24)


### Bug Fixes

* 🐛 automatically recover from scanner sleep/wake reconnects ([#27](https://github.com/whizzzkid/scan-station/issues/27)) ([50db69e](https://github.com/whizzzkid/scan-station/commit/50db69e81ff093f71ee59bfc832ff8fbd6f2d357))

## [2.0.0](https://github.com/whizzzkid/scan-station/compare/v1.0.0...v2.0.0) (2026-12-05)


### ⚠ BREAKING CHANGES

* the Rust rewrite replaces the v1 shell-script image. The lowercase env vars (vendor, dpi, mode, file_prefix, date_format) are no longer read, date formats use Chrono strftime, /etc/scanbd/scripts/scan.sh overlays no longer run, and pages are rotated 180° and reversed by default. Release-As: 2.0.0

### Features

* ✨ Initial Setup + Workflow ([50ef7b7](https://github.com/whizzzkid/scan-station/commit/50ef7b7ccc06ea7e826584e07d7084e584101da0))
* Add tzdata and unpaper support. ([#2](https://github.com/whizzzkid/scan-station/issues/2)) ([856e9ec](https://github.com/whizzzkid/scan-station/commit/856e9ec0a589bc2aae33a8c70ec63f6448bac4d5))
* **backends:** ✨ fallback backends, default retries, Papra fixes [rust-rewrite-part-3/3] ([#10](https://github.com/whizzzkid/scan-station/issues/10)) ([1a6db88](https://github.com/whizzzkid/scan-station/commit/1a6db88b948d3db9c384e84f322d536fea3d0cdc))
* rewrite scan-station in Rust with multi-backend uploads ([#8](https://github.com/whizzzkid/scan-station/issues/8)) ([3340c06](https://github.com/whizzzkid/scan-station/commit/3340c06c309deaf39269997ad3232268a6ffedfc))


### Bug Fixes

* 🐛 harden scanbd env, backends, and Docker runtime for device testing [rust-rewrite-part-2/2] ([#9](https://github.com/whizzzkid/scan-station/issues/9)) ([e2c2e6a](https://github.com/whizzzkid/scan-station/commit/e2c2e6a526aebd026acea33f746b2425716532ff))
* 🐛 stack review follow-ups (release-please, gdrive, discovery, image lifecycle) ([#14](https://github.com/whizzzkid/scan-station/issues/14)) ([3856d28](https://github.com/whizzzkid/scan-station/commit/3856d28dc8ecb3373cb3234bacbbafaf9fb88267))
* **docs:** 📝 Add more info + missing dep ([8de30dd](https://github.com/whizzzkid/scan-station/commit/8de30dda714302ff46dd6b8d340078e923af6bfe))
* **release:** 🐛 let release-please open its release PR ([#19](https://github.com/whizzzkid/scan-station/issues/19)) ([a90d1cb](https://github.com/whizzzkid/scan-station/commit/a90d1cb6d212cfc9bfafd47a5bc832e2dfb3cc1d))
* **scan:** 🐛 free the scanner button while uploads run in the background ([#17](https://github.com/whizzzkid/scan-station/issues/17)) ([104def9](https://github.com/whizzzkid/scan-station/commit/104def99475aa2247e141ee0b96baf4fe9878ff7))
* **scan:** 🐛 rotate and reorder scanned pages, configurable in config.toml ([#13](https://github.com/whizzzkid/scan-station/issues/13)) ([1fb9742](https://github.com/whizzzkid/scan-station/commit/1fb97423702323b9dfd568bf8bce530b991948c3))
* **scan:** fix missing pages in scans. ([#4](https://github.com/whizzzkid/scan-station/issues/4)) ([83a987b](https://github.com/whizzzkid/scan-station/commit/83a987b320bb98759fa6124a51cb5c88625b4474))
* **scan:** Prevent Clobbering Scanned Filenames ([#5](https://github.com/whizzzkid/scan-station/issues/5)) ([1783a78](https://github.com/whizzzkid/scan-station/commit/1783a78e7f248fa4879a795b5bbf9c0793330946))
* **scan:** Try cropping images again. ([#6](https://github.com/whizzzkid/scan-station/issues/6)) ([22a00ed](https://github.com/whizzzkid/scan-station/commit/22a00ed9058e1fda42d3f2224a6645e81a8e4eae))
* Slow!, Remove unpaper and instead add parallel. ([#3](https://github.com/whizzzkid/scan-station/issues/3)) ([e3ea3dd](https://github.com/whizzzkid/scan-station/commit/e3ea3dd86261020c24935a5305a99a573dac2c44))
* **temporal:** Add nano-second precision, to avoid collisions. ([#1](https://github.com/whizzzkid/scan-station/issues/1)) ([6ab109d](https://github.com/whizzzkid/scan-station/commit/6ab109d130b06dea6c95186ede47fcbb8d8615aa))


### Performance Improvements

* **gha:** ⚡️ Improve build speeds and artifacts size. ([#12](https://github.com/whizzzkid/scan-station/issues/12)) ([adf26c6](https://github.com/whizzzkid/scan-station/commit/adf26c6300ee19e9f3af370a798359366866e1a7))


### Documentation

* 📝 document the v1 → v2 breaking changes ([#22](https://github.com/whizzzkid/scan-station/issues/22)) ([c872385](https://github.com/whizzzkid/scan-station/commit/c8723854de1fb616127ec764e9918dd5976c9992))
