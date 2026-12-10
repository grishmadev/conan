# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.2.1](https://github.com/grishmadev/conan/compare/conan-protocol-v2.1.0...conan-protocol-v2.2.1) - 2026-12-10

### Added

- *(database, protocol, kademlia)* change peer address from string to [u8; 32]
- *(protocol)* allow servers to share commands besides only text messages
- integrate updated kademlia to protocol
- *(protocol)* notify user when they lack admin rights
- *(protocol)* sync group membership from commit add/remove proposals
- *(protocol)* load existing group from storage when a peer joins
- *(protocol)* add GroupOptions enum for group member actions
- add proper logging with different log flags
- optimize config function, add tests
- add handling for proposal messages like self removal

### Fixed

- *(protocol)* add ADDRESS_LENGTH for admin serialize & deserializations
- *(protocol)* fix admin assigns, promote, demote members
- improve comments
- remove unnecessary crate
- *(protocol)* upsert self peer address instead of replacing row
- *(protocol)* break slave command loop when channel closes
- update logs and return messages
- update `add_member` to add peer conditionally without extra prompt
- Add proper error logging
- fix commit error by adding capabilities on KeyPackages
- remove debug logs and print statements
- update code, add proper commenting
- add capabilities to enable extensions in group
- remove unnecessary logs from signing key function
- update function to start for the first time

### Other

- *(tui, protocol)* fix warnings
- remove unnecessary code & crates
- *(protocol, server)* add/modify logging/comments for better debugging & code readability
- fixed `function too long` warning by dividing match to its own child function
- integrate kademlia routing table to groups
- add kademlia crate
- *(server)* document command handlers and drop empty functions module
- *(protocol)* give ConanError::NotFound a descriptive message
- update function implementation
- remove unneeded libraries from crates
- rename functions for better understandability and improve code
