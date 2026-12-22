//! Profile-level composite report composer registration.
//!
//! Component crates and the composition root register composers through
//! [`register_profile_composer!`](crate::register_profile_composer); the
//! profile runtime discovers them without a hardcoded list.

pub use rhetsim_core::profile::*;

/// Factory returning one static profile composer.
pub type ProfileComposerFactory = fn() -> &'static dyn ProfileComposer;

/// Distributed slice populated by `register_profile_composer!`.
#[linkme::distributed_slice]
pub static PROFILE_COMPOSERS: [ProfileComposerFactory] = [..];

/// Profile-level report composers contributed by linked components.
pub fn profile_composers() -> Vec<&'static dyn ProfileComposer> {
    let mut composers: Vec<_> = PROFILE_COMPOSERS.iter().map(|factory| factory()).collect();
    composers.sort_by_key(|composer| composer.profile_key());
    composers
}
