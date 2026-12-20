//! CLI-level x86 KVM tests.

#![cfg(target_arch = "x86_64")]

#[path = "../support/mod.rs"]
mod support;
use std::process::Command;

#[path = "x86_kvm/helpers.rs"]
mod helpers;
#[path = "x86_kvm/manifest.rs"]
mod manifest;
#[path = "x86_kvm/quick.rs"]
mod quick;
#[path = "x86_kvm/virtio.rs"]
mod virtio;
