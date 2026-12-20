//! F1.1 — CLI domain document handling.

#[path = "../support/mod.rs"]
mod support;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[path = "domains/boot.rs"]
mod boot;
#[path = "domains/catalog.rs"]
mod catalog;
#[path = "domains/fixtures.rs"]
mod fixtures;
#[path = "domains/helpers.rs"]
mod helpers;
#[path = "domains/topology.rs"]
mod topology;
