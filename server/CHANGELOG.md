# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.2.1](https://github.com/grishmadev/conan/compare/conan-chat-server-v2.1.0...conan-chat-server-v2.2.1) - 2026-12-10

### Added

- update code for better logging
- *(server)* add group creator as admin member

### Fixed

- improve comments
- update logs and return messages
- remove group from openmls database as well upon delete
- update code, add proper commenting
- update function to start for the first time

### Other

- *(protocol, server)* add/modify logging/comments for better debugging & code readability
- *(server)* remove debug statements, improve code density
- integrate kademlia routing table to groups
- *(server)* document command handlers and drop empty functions module
- *(protocol)* give ConanError::NotFound a descriptive message
- update function implementation
- remove excessive log
- rename functions for better understandability and improve code
