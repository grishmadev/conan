# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.2.1](https://github.com/grishmadev/conan/compare/conan-database-v2.1.0...conan-database-v2.2.1) - 2026-12-10

### Added

- *(database, protocol, kademlia)* change peer address from string to [u8; 32]
- update and optimize database functions

### Fixed

- *(database)* remove unnecessary text
- *(database)* stop inserting self as member and use plain member insert
- add proper comments, optimize database functions and add tests

### Other

- remove unnecessary code & crates
- remove unneeded libraries from crates
