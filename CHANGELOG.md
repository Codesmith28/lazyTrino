# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added
- Resizable bottom status/inspector panel border via mouse drag, clamped to `4..=(term_height / 2).max(4)`.

### Changed
- Stopped cancelling/dropping in-flight `FetchPartitionCount` requests when skimming through partitions so counts load concurrently and populate beside each partition.
