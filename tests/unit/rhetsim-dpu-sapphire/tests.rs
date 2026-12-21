#![allow(dead_code)]
use rhetsim_dpu_sapphire::regs::*;
use rhetsim_dpu_sapphire::*;
use rhetsim_kit::boot::{AssetKind, BootContext, BootDesc, LoadedBootAsset};
use rhetsim_kit::function_reset::FunctionResetSink;
use rhetsim_kit::iommu::IommuPerms;
use rhetsim_kit::mem::GuestMem;
use rhetsim_kit::rhetsim_core::irq::MsiSender;
use rhetsim_pci::PciFunction;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
// Link anchors for the dev-dependency crates' linkme registrations.
use rhetsim_kit::error::{RhetError, RhetResult};
use rhetsim_kit::rhetsim_core::irq::MsiDesc;
use rhetsim_kit::time::{ClockDomain, Timeline};
use rhetsim_pci::PciHost;
use rhetsim_virtio as _;
use rhetsim_virtio_net as _;
use std::time::{Duration, Instant};

mod dma;
mod endpoint;
mod helpers;
mod inner_os;
mod sriov;
