//! Local IP packages (`ip.toml`), library store, conformance gate and
//! session-scoped load/unload state.
//!
//! An IP package is a directory with an `ip.toml` manifest, one or more
//! per-platform dynamic plugin libraries, optional config/schema/docs and a
//! `conformance/` area. `install` validates the package, loads its dynamic
//! library, runs the Component Kit conformance harness for every declared
//! class and only then commits the package into the local library with
//! digest/conformance metadata. `load` verifies the installed package digest
//! and conformance report digests before registering its classes.

mod conformance;
mod install;
mod library;
mod manifest;
mod model;
mod package;
mod plugin;
mod session;

pub use library::{InstalledOutcome, IpLibrary, LoadedIp};
pub use manifest::{
    host_platform, load_manifest, parse_spec, validate_manifest, validate_rel_path,
};
pub use model::{
    InstalledRecord, IpAuditEvidence, IpAuditRecord, IpClassEvidence, IpClassRecord, IpClassSpec,
    IpError, IpEvidence, IpLibrarySpec, IpManifest, IP_INSTALL_SCHEMA_VERSION, IP_LIBRARY_ENV,
    IP_MANIFEST_SCHEMA_VERSION,
};
pub use package::package_digest;
pub use session::IpSession;

pub(crate) use conformance::{run_conformance, write_generated_reports};
pub(crate) use install::{load_verified, now_unix_ns, read_install_record, verify_installed_tree};
pub(crate) use manifest::validate_id;
pub(crate) use package::copy_package_tree;
pub(crate) use plugin::{class_kinds, live_kind_conflicts, load_source_plugin};
