//! virtio-net backend selection and provider contract.

use crate::{RxKicker, VirtioBackend};
use rhetsim_core::error::{OmniError, OmniResult};
use std::sync::Arc;

/// Description of a virtio-net packet backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetBackendKind {
    Null,
    Loopback,
    SocketConnect(String),
    SocketListen(String),
    Tap(Option<String>),
    User,
}

impl NetBackendKind {
    /// Parse a backend description such as `null`, `loopback`,
    /// `socket-connect:127.0.0.1:4444`, `socket-listen:127.0.0.1:4444` or
    /// `tap:rhet0` (`tap` uses `rhet0`).
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "null" => Some(Self::Null),
            "loopback" => Some(Self::Loopback),
            "user" | "slirp" => Some(Self::User),
            "tap" => Some(Self::Tap(None)),
            _ => {
                if let Some(address) = value.strip_prefix("socket-connect:") {
                    (!address.is_empty()).then(|| Self::SocketConnect(address.to_string()))
                } else if let Some(address) = value.strip_prefix("socket-listen:") {
                    (!address.is_empty()).then(|| Self::SocketListen(address.to_string()))
                } else if let Some(name) = value.strip_prefix("tap:") {
                    (!name.is_empty()).then(|| Self::Tap(Some(name.to_string())))
                } else {
                    None
                }
            }
        }
    }

    /// Whether this backend needs a host-side RX kicker.
    pub fn needs_kick(&self) -> bool {
        matches!(
            self,
            Self::SocketConnect(_) | Self::SocketListen(_) | Self::Tap(_) | Self::User
        )
    }
}

/// Factory that builds a virtio-net device backend.
pub type VirtioNetBackendFactory =
    fn([u8; 6], &NetBackendKind, Arc<dyn RxKicker>) -> OmniResult<Box<dyn VirtioBackend>>;

/// Functions supplied by the linked virtio-net device component.
pub struct VirtioNetOps {
    pub create_backend: VirtioNetBackendFactory,
}

/// Distributed slice populated by `register_virtio_net_provider!`.
#[linkme::distributed_slice]
pub static VIRTIO_NET_PROVIDERS: [fn() -> &'static VirtioNetOps] = [..];

/// Register the virtio-net implementation used by [`net_backend`].
#[macro_export]
macro_rules! register_virtio_net_provider {
    ($factory:path, $name:ident) => {
        #[$crate::linkme::distributed_slice($crate::VIRTIO_NET_PROVIDERS)]
        #[linkme(crate = $crate::linkme)]
        static $name: fn() -> &'static $crate::VirtioNetOps = $factory;
    };
}

/// Create a virtio-net device backend with `mac` and backend `kind`.
pub fn net_backend(
    mac: [u8; 6],
    kind: &NetBackendKind,
    kicker: Arc<dyn RxKicker>,
) -> OmniResult<Box<dyn VirtioBackend>> {
    let ops = VIRTIO_NET_PROVIDERS
        .iter()
        .next()
        .map(|factory| factory())
        .ok_or(OmniError::NotSupported(
            "no virtio-net component is linked into this build",
        ))?;
    (ops.create_backend)(mac, kind, kicker)
}
