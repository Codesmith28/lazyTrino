# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added
- Pressing `Enter` in the `C` column modal now hops to the column under the cursor (or the next active column after it if hidden).
- Resizable bottom status/inspector panel border via mouse drag, clamped to `4..=(term_height / 2).max(4)`.

### Changed
- Bound the filter modal shortcut strictly to `F` (removed lowercase `f`).
- Stopped cancelling/dropping in-flight `FetchPartitionCount` requests when skimming through partitions so counts load concurrently and populate beside each partition.
