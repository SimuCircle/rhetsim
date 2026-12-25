//! IOMMU domains, IOVA translation and interrupt remapping (E3).
//!
//! The model is a per-device domain table with explicit IOVA mappings:
//!
//! * a device is attached to at most one domain; unattached devices cannot
//!   translate anything (default deny);
//! * a mapping grants read and/or write access to an IOVA range;
//! * an interrupt remap table maps `(device, index)` to an MSI description and
//!   is invalidated per device on FLR;
//! * translation and remap failures are reported to an optional [`Checker`]
//!   as `iommu_*` violations; `CheckerMode::Fail` turns them into
//!   `CheckerViolation` errors.
//!
//! This is the reusable E3 slice for the existing virtio-iommu and for the
//! future SR-IOV per-VF domains.

use crate::checker::{Checker, CheckerMode, Violation};
use crate::error::{RhetError, RhetResult};
use crate::irq::MsiDesc;
use crate::mem::{MemAccessKind, MemAccessSize};
use crate::sync::MutexExt;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Stable device identifier (VIOT endpoint id for PCI functions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub u32);

/// Stable IOMMU domain identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DomainId(pub u32);

/// Access rights granted by a mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IommuPerms {
    /// Read access.
    pub read: bool,
    /// Write access.
    pub write: bool,
}

impl IommuPerms {
    /// Read and write.
    pub const fn rw() -> Self {
        Self {
            read: true,
            write: true,
        }
    }

    /// Read only.
    pub const fn ro() -> Self {
        Self {
            read: true,
            write: false,
        }
    }

    /// Write only.
    pub const fn wo() -> Self {
        Self {
            read: false,
            write: true,
        }
    }
}

/// Direction of an IOMMU translation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IommuAccess {
    /// Device reads from memory.
    Read,
    /// Device writes to memory.
    Write,
}

impl IommuAccess {
    fn kind(self) -> MemAccessKind {
        match self {
            Self::Read => MemAccessKind::Read,
            Self::Write => MemAccessKind::Write,
        }
    }

    fn allowed(self, perms: IommuPerms) -> bool {
        match self {
            Self::Read => perms.read,
            Self::Write => perms.write,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Mapping {
    iova_start: u64,
    iova_end: u64,
    pa_start: u64,
    perms: IommuPerms,
}

/// Maximum number of endpoints attached to one IOMMU.
pub const MAX_IOMMU_ENDPOINTS: usize = 1024;
/// Maximum number of effective domains tracked by one IOMMU.
pub const MAX_IOMMU_DOMAINS: usize = 1024;
/// Maximum number of mappings in one IOMMU domain.
pub const MAX_IOMMU_MAPPINGS_PER_DOMAIN: usize = 1024;
/// Maximum number of mappings across every IOMMU domain.
pub const MAX_IOMMU_MAPPINGS_TOTAL: usize = 4096;

/// One non-overlapping first-match segment for an access-specific lookup view.
#[derive(Debug, Clone, Copy)]
struct ViewSegment {
    end: u64,
    mapping: usize,
}

#[derive(Debug, Default)]
struct DomainState {
    mappings: Vec<Mapping>,
    read_view: BTreeMap<u64, ViewSegment>,
    write_view: BTreeMap<u64, ViewSegment>,
}

impl DomainState {
    /// Insert one mapping and update the access-specific first-match views.
    ///
    /// Views are built in insertion order: a new mapping only occupies ranges
    /// not already claimed by an earlier mapping that permits the access.
    fn push_mapping(&mut self, mapping: Mapping) {
        let index = self.mappings.len();
        for access in [IommuAccess::Read, IommuAccess::Write] {
            if !access.allowed(mapping.perms) {
                continue;
            }
            let view = match access {
                IommuAccess::Read => &mut self.read_view,
                IommuAccess::Write => &mut self.write_view,
            };
            let mut covered: Vec<(u64, u64)> = Vec::new();
            if let Some((&start, segment)) = view.range(..mapping.iova_start).next_back() {
                if segment.end > mapping.iova_start {
                    covered.push((start, segment.end));
                }
            }
            for (&start, segment) in view.range(mapping.iova_start..mapping.iova_end) {
                covered.push((start, segment.end));
            }
            let mut ranges = vec![(mapping.iova_start, mapping.iova_end)];
            for (cut_start, cut_end) in covered {
                ranges = ranges
                    .into_iter()
                    .flat_map(|(range_start, range_end)| {
                        split_around(range_start, range_end, cut_start, cut_end)
                    })
                    .collect();
            }
            for (start, end) in ranges {
                if start < end {
                    view.insert(
                        start,
                        ViewSegment {
                            end,
                            mapping: index,
                        },
                    );
                }
            }
        }
        self.mappings.push(mapping);
    }

    /// Rebuild both access lookup views after an unmap/split.
    fn rebuild_views(&mut self) {
        self.read_view.clear();
        self.write_view.clear();
        let mappings = std::mem::take(&mut self.mappings);
        for mapping in mappings {
            self.push_mapping(mapping);
        }
    }

    fn first_mapping_segment(&self, iova: u64, access: IommuAccess) -> Option<usize> {
        let view = match access {
            IommuAccess::Read => &self.read_view,
            IommuAccess::Write => &self.write_view,
        };
        let (_, segment) = view.range(..=iova).next_back()?;
        (iova < segment.end).then_some(segment.mapping)
    }
}

/// Split `[range_start, range_end)` around the covered interval
/// `[cut_start, cut_end)`.
fn split_around(range_start: u64, range_end: u64, cut_start: u64, cut_end: u64) -> Vec<(u64, u64)> {
    if cut_end <= range_start || cut_start >= range_end {
        return vec![(range_start, range_end)];
    }
    let mut out = Vec::new();
    if range_start < cut_start {
        out.push((range_start, cut_start));
    }
    if cut_end < range_end {
        out.push((cut_end, range_end));
    }
    out
}

#[derive(Debug, Default)]
struct IommuState {
    domains: BTreeMap<DomainId, DomainState>,
    devices: BTreeMap<DeviceId, DomainId>,
}

/// IOMMU with per-device domains.
pub struct Iommu {
    state: Mutex<IommuState>,
    irq: IrqRemapTable,
    checker: Option<Arc<dyn Checker>>,
}

impl Iommu {
    /// Create an IOMMU with no device attached (default deny).
    pub fn new() -> Self {
        Self {
            state: Mutex::new(IommuState::default()),
            irq: IrqRemapTable::new(),
            checker: None,
        }
    }

    /// Create an IOMMU that reports violations to `checker`.
    pub fn with_checker(checker: Arc<dyn Checker>) -> Self {
        Self {
            state: Mutex::new(IommuState::default()),
            irq: IrqRemapTable::with_checker(Arc::clone(&checker)),
            checker: Some(checker),
        }
    }

    /// Attach a device to a domain (an existing attachment is replaced).
    pub fn attach(&self, device: DeviceId, domain: DomainId) {
        let _ = self.try_attach(device, domain);
    }

    /// Attach a device to a domain, enforcing endpoint and domain caps.
    pub fn try_attach(&self, device: DeviceId, domain: DomainId) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        if !state.devices.contains_key(&device) && state.devices.len() >= MAX_IOMMU_ENDPOINTS {
            return Err(RhetError::InvalidConfig(format!(
                "IOMMU endpoint limit {MAX_IOMMU_ENDPOINTS} reached"
            )));
        }
        if !state.domains.contains_key(&domain) {
            if state.domains.len() >= MAX_IOMMU_DOMAINS {
                return Err(RhetError::InvalidConfig(format!(
                    "IOMMU domain limit {MAX_IOMMU_DOMAINS} reached"
                )));
            }
            state.domains.insert(domain, DomainState::default());
        }
        state.devices.insert(device, domain);
        Ok(())
    }

    /// Detach a device; it can no longer translate.
    pub fn detach(&self, device: DeviceId) {
        {
            let mut state = self.state.lock_or_recover();
            state.devices.remove(&device);
        }
    }

    /// The domain a device is attached to.
    pub fn device_domain(&self, device: DeviceId) -> Option<DomainId> {
        self.state.lock_or_recover().devices.get(&device).copied()
    }

    /// Map `[iova_start, iova_end)` to `pa_start` in a domain.
    ///
    /// Overlapping mappings are allowed; translation uses the first match.
    pub fn map(
        &self,
        domain: DomainId,
        iova_start: u64,
        iova_end: u64,
        pa_start: u64,
        perms: IommuPerms,
    ) -> RhetResult<()> {
        if iova_end <= iova_start {
            return Err(RhetError::InvalidConfig(format!(
                "IOMMU map with empty range {iova_start:#x}..{iova_end:#x}"
            )));
        }
        if pa_start.checked_add(iova_end - iova_start).is_none() {
            return Err(RhetError::InvalidConfig(format!(
                "IOMMU map at {iova_start:#x} overflows PA {pa_start:#x}"
            )));
        }
        let mut state = self.state.lock_or_recover();
        if !state.domains.contains_key(&domain) && state.domains.len() >= MAX_IOMMU_DOMAINS {
            return Err(RhetError::InvalidConfig(format!(
                "IOMMU domain limit {MAX_IOMMU_DOMAINS} reached"
            )));
        }
        let total: usize = state
            .domains
            .values()
            .map(|entry| entry.mappings.len())
            .sum();
        if total >= MAX_IOMMU_MAPPINGS_TOTAL {
            return Err(RhetError::InvalidConfig(format!(
                "IOMMU total mapping limit {MAX_IOMMU_MAPPINGS_TOTAL} reached"
            )));
        }
        let domain_state = state.domains.entry(domain).or_default();
        if domain_state.mappings.len() >= MAX_IOMMU_MAPPINGS_PER_DOMAIN {
            return Err(RhetError::InvalidConfig(format!(
                "IOMMU mapping limit {MAX_IOMMU_MAPPINGS_PER_DOMAIN} reached for domain {}",
                domain.0
            )));
        }
        domain_state.push_mapping(Mapping {
            iova_start,
            iova_end,
            pa_start,
            perms,
        });
        Ok(())
    }

    /// Unmap `[iova_start, iova_end)`, splitting mappings at the boundaries.
    pub fn unmap(&self, domain: DomainId, iova_start: u64, iova_end: u64) {
        if iova_end <= iova_start {
            return;
        }
        let mut state = self.state.lock_or_recover();
        let Some(domain_state) = state.domains.get_mut(&domain) else {
            return;
        };
        let old = std::mem::take(&mut domain_state.mappings);
        let mut mappings = Vec::with_capacity(old.len());
        for mapping in old {
            if mapping.iova_end <= iova_start || mapping.iova_start >= iova_end {
                mappings.push(mapping);
                continue;
            }
            if mapping.iova_start < iova_start {
                mappings.push(Mapping {
                    iova_end: iova_start,
                    ..mapping
                });
            }
            if mapping.iova_end > iova_end {
                mappings.push(Mapping {
                    iova_start: iova_end,
                    pa_start: mapping.pa_start + (iova_end - mapping.iova_start),
                    ..mapping
                });
            }
        }
        domain_state.mappings = mappings;
        domain_state.rebuild_views();
    }

    /// Clear every mapping and device attachment, including IRQ remaps.
    pub fn clear_all(&self) {
        {
            let mut state = self.state.lock_or_recover();
            state.domains.clear();
            state.devices.clear();
        }
        self.irq.clear();
    }

    /// Clear one domain: mappings, attached devices and their IRQ remaps.
    pub fn reset_domain(&self, domain: DomainId) {
        let devices: Vec<DeviceId> = {
            let mut state = self.state.lock_or_recover();
            state.domains.remove(&domain);
            let devices = state
                .devices
                .iter()
                .filter(|(_, attached)| **attached == domain)
                .map(|(device, _)| *device)
                .collect();
            for device in &devices {
                state.devices.remove(device);
            }
            devices
        };
        for device in devices {
            self.irq.invalidate_device(device);
        }
    }

    /// FLR: detach a device and invalidate its interrupt remaps.
    ///
    /// Domain mappings are shared state and are kept (VT-d semantics: the
    /// device context is invalidated, the domain page tables are not).
    pub fn reset_device(&self, device: DeviceId) {
        self.detach(device);
        self.irq.invalidate_device(device);
    }

    /// Translate an IOVA for a device.
    pub fn translate(
        &self,
        device: DeviceId,
        iova: u64,
        len: u64,
        access: IommuAccess,
    ) -> RhetResult<u64> {
        let domain = self.device_domain(device);
        let Some(domain) = domain else {
            return Err(self.deny(
                violation(
                    "iommu_no_domain",
                    iova,
                    len,
                    access,
                    device,
                    format!("device {} is not attached to an IOMMU domain", device.0),
                ),
                RhetError::AddressNotMapped(iova),
            ));
        };
        self.translate_in(domain, device, iova, len, access)
    }

    /// Translate an IOVA in an explicit domain (no device attachment needed).
    pub fn translate_domain(
        &self,
        domain: DomainId,
        iova: u64,
        len: u64,
        access: IommuAccess,
    ) -> RhetResult<u64> {
        self.translate_in(domain, DeviceId(u32::MAX), iova, len, access)
    }

    /// Translate without a domain filter (single-device compatibility path).
    pub fn translate_any(&self, iova: u64, len: u64, access: IommuAccess) -> RhetResult<u64> {
        let state = self.state.lock_or_recover();
        let found = state
            .domains
            .values()
            .find_map(|domain| translate_domain_state(domain, iova, len, access));
        drop(state);
        match found {
            Some(pa) => Ok(pa),
            None => Err(self.deny(
                violation(
                    "iommu_unmapped",
                    iova,
                    len,
                    access,
                    DeviceId(u32::MAX),
                    format!("no domain mapping for IOVA {iova:#x}+{len:#x}"),
                ),
                RhetError::AddressNotMapped(iova),
            )),
        }
    }

    /// End of the first mapping that covers `iova` and permits `access`.
    ///
    /// Callers use this to split a transfer so each chunk stays within one
    /// IOMMU mapping.
    pub fn mapping_end(&self, device: DeviceId, iova: u64, access: IommuAccess) -> Option<u64> {
        let domain = self.device_domain(device)?;
        let state = self.state.lock_or_recover();
        let domain_state = state.domains.get(&domain)?;
        if let Some(index) = domain_state.first_mapping_segment(iova, access) {
            if let Some(mapping) = domain_state.mappings.get(index) {
                if iova >= mapping.iova_start
                    && iova < mapping.iova_end
                    && access.allowed(mapping.perms)
                {
                    return Some(mapping.iova_end);
                }
            }
        }
        domain_state.mappings.iter().find_map(|mapping| {
            (iova >= mapping.iova_start && iova < mapping.iova_end && access.allowed(mapping.perms))
                .then_some(mapping.iova_end)
        })
    }

    /// Program an interrupt remap entry for `(device, index)`.
    pub fn program_irq(&self, device: DeviceId, index: u32, desc: MsiDesc) -> RhetResult<()> {
        self.irq.program(device, index, desc)
    }

    /// Mask or unmask an interrupt remap entry.
    pub fn mask_irq(&self, device: DeviceId, index: u32, masked: bool) -> RhetResult<()> {
        self.irq.mask(device, index, masked)
    }

    /// Look up the remapped interrupt for `(device, index)`.
    pub fn lookup_irq(&self, device: DeviceId, index: u32) -> RhetResult<MsiDesc> {
        self.irq.lookup(device, index)
    }

    /// Invalidate every remap entry of a device.
    pub fn invalidate_irq(&self, device: DeviceId) {
        self.irq.invalidate_device(device);
    }

    /// Whether the device has any interrupt remap entries.
    pub fn has_irq_entries(&self, device: DeviceId) -> bool {
        self.irq.has_entries(device)
    }

    fn translate_in(
        &self,
        domain: DomainId,
        device: DeviceId,
        iova: u64,
        len: u64,
        access: IommuAccess,
    ) -> RhetResult<u64> {
        let state = self.state.lock_or_recover();
        let Some(domain_state) = state.domains.get(&domain) else {
            return Err(self.deny(
                violation(
                    "iommu_unmapped",
                    iova,
                    len,
                    access,
                    device,
                    format!("domain {} has no mappings", domain.0),
                ),
                RhetError::AddressNotMapped(iova),
            ));
        };
        // Distinguish "no mapping" from "mapping without permission" so the
        // checker can report a precise rule.
        if let Some(pa) = translate_domain_state(domain_state, iova, len, access) {
            return Ok(pa);
        }
        let permitted = domain_state
            .mappings
            .iter()
            .any(|mapping| mapping_contains(mapping, iova, len));
        let (rule, detail) = if permitted {
            (
                "iommu_permission",
                format!(
                    "domain {} denies {} access at IOVA {iova:#x}+{len:#x}",
                    domain.0,
                    access.name()
                ),
            )
        } else {
            (
                "iommu_unmapped",
                format!(
                    "domain {} has no mapping for IOVA {iova:#x}+{len:#x}",
                    domain.0
                ),
            )
        };
        let fallback = if permitted {
            RhetError::PermissionDenied(format!(
                "IOMMU device {} {} access at {iova:#x}",
                device.0,
                access.name()
            ))
        } else {
            RhetError::AddressNotMapped(iova)
        };
        Err(self.deny(violation(rule, iova, len, access, device, detail), fallback))
    }

    fn deny(&self, violation: Violation, fallback: RhetError) -> RhetError {
        if let Some(checker) = &self.checker {
            if checker.mode() == CheckerMode::Off {
                return fallback;
            }
            if let Err(error) = checker.report(violation) {
                return error;
            }
        }
        fallback
    }
}

impl Default for Iommu {
    fn default() -> Self {
        Self::new()
    }
}

/// Runtime programming interface for a TranslationDomain boundary.
///
/// Device models and host adapters mutate the boundary-owned translation state
/// through this trait instead of owning a private IOVA table. Stream ids are
/// the requester/endpoint ids used by [`TranslationState::translate`].
pub trait IommuProgram: Send + Sync {
    /// Attach `stream` to `domain` (replacing any previous attachment).
    fn attach(&self, stream: u32, domain: DomainId) -> RhetResult<()>;
    /// Detach `stream`; it can no longer translate.
    fn detach(&self, stream: u32) -> RhetResult<()>;
    /// Map `[iova_start, iova_end)` to `pa_start` in `domain`.
    fn map(
        &self,
        domain: DomainId,
        iova_start: u64,
        iova_end: u64,
        pa_start: u64,
        perms: IommuPerms,
    ) -> RhetResult<()>;
    /// Unmap `[iova_start, iova_end)` from `domain`.
    fn unmap(&self, domain: DomainId, iova_start: u64, iova_end: u64);
    /// Translate an IOVA for `stream`.
    fn translate(&self, stream: u32, iova: u64, len: u64, access: IommuAccess) -> RhetResult<u64>;
    /// Invalidate one stream (FLR scope).
    fn reset_stream(&self, stream: u32);
    /// Invalidate every stream and mapping.
    fn clear(&self);
}

/// Lookup of TranslationDomain boundary programming handles by boundary id.
pub trait TranslationDomainLookup: Send + Sync {
    /// Programming handle for the TranslationDomain boundary `id`.
    fn translation_domain(&self, id: &str) -> Option<Arc<dyn IommuProgram>>;

    /// Whether any TranslationDomain boundary is registered.
    fn has_translation_domains(&self) -> bool {
        false
    }
}

/// Stream attachment table over the core [`Iommu`], owned by a
/// TranslationDomain boundary.
pub struct TranslationState {
    iommu: Iommu,
    streams: Mutex<BTreeMap<u32, DomainId>>,
}

impl Default for TranslationState {
    fn default() -> Self {
        Self::new()
    }
}

impl TranslationState {
    /// Create an empty, default-deny translation state.
    pub fn new() -> Self {
        Self {
            iommu: Iommu::new(),
            streams: Mutex::new(BTreeMap::new()),
        }
    }

    /// Create a state reporting IOMMU violations to `checker`.
    pub fn with_checker(checker: Arc<dyn Checker>) -> Self {
        Self {
            iommu: Iommu::with_checker(checker),
            streams: Mutex::new(BTreeMap::new()),
        }
    }

    fn streams(&self) -> std::sync::MutexGuard<'_, BTreeMap<u32, DomainId>> {
        self.streams.lock_or_recover()
    }

    /// The underlying core IOMMU (domains, mappings, interrupt remaps).
    pub fn iommu(&self) -> &Iommu {
        &self.iommu
    }

    /// Attach `stream` to `domain`.
    pub fn attach(&self, stream: u32, domain: DomainId) -> RhetResult<()> {
        self.iommu.try_attach(DeviceId(stream), domain)?;
        self.streams().insert(stream, domain);
        Ok(())
    }

    /// Detach `stream`.
    pub fn detach(&self, stream: u32) -> RhetResult<()> {
        self.streams().remove(&stream);
        self.iommu.detach(DeviceId(stream));
        Ok(())
    }

    /// Map an IOVA range in the domain attached to `stream`.
    pub fn map(
        &self,
        stream: u32,
        iova_start: u64,
        iova_end: u64,
        pa_start: u64,
        perms: IommuPerms,
    ) -> RhetResult<()> {
        let domain = self.streams().get(&stream).copied().ok_or_else(|| {
            RhetError::InvalidConfig(format!("stream {stream:#x} is not attached"))
        })?;
        self.map_in_domain(domain, iova_start, iova_end, pa_start, perms)
    }

    /// Map an IOVA range in an explicit domain.
    pub fn map_in_domain(
        &self,
        domain: DomainId,
        iova_start: u64,
        iova_end: u64,
        pa_start: u64,
        perms: IommuPerms,
    ) -> RhetResult<()> {
        self.iommu
            .map(domain, iova_start, iova_end, pa_start, perms)
    }

    /// Unmap an IOVA range in the domain attached to `stream`.
    pub fn unmap(&self, stream: u32, iova_start: u64, iova_end: u64) {
        if let Some(domain) = self.streams().get(&stream).copied() {
            self.iommu.unmap(domain, iova_start, iova_end);
        }
    }

    /// Unmap an IOVA range in an explicit domain.
    pub fn unmap_in_domain(&self, domain: DomainId, iova_start: u64, iova_end: u64) {
        self.iommu.unmap(domain, iova_start, iova_end);
    }

    /// Translate an IOVA for `stream`.
    pub fn translate(
        &self,
        stream: u32,
        iova: u64,
        len: u64,
        access: IommuAccess,
    ) -> RhetResult<u64> {
        self.iommu.translate(DeviceId(stream), iova, len, access)
    }

    /// Translate an IOVA in an explicit domain (no stream attachment needed).
    pub fn translate_domain(
        &self,
        domain: DomainId,
        iova: u64,
        len: u64,
        access: IommuAccess,
    ) -> RhetResult<u64> {
        self.iommu.translate_domain(domain, iova, len, access)
    }

    /// End of the first permitted mapping covering `iova` for `stream`.
    pub fn mapping_end(&self, stream: u32, iova: u64, access: IommuAccess) -> Option<u64> {
        self.iommu.mapping_end(DeviceId(stream), iova, access)
    }

    /// Invalidate one stream (FLR scope).
    pub fn reset_stream(&self, stream: u32) {
        {
            let mut streams = self.streams.lock_or_recover();
            streams.remove(&stream);
        }
        self.iommu.reset_device(DeviceId(stream));
    }

    /// Invalidate every stream and mapping.
    pub fn clear(&self) {
        {
            let mut streams = self.streams.lock_or_recover();
            for stream in streams.keys() {
                self.iommu.reset_device(DeviceId(*stream));
            }
            streams.clear();
        }
        self.iommu.clear_all();
    }
}

impl IommuProgram for TranslationState {
    fn attach(&self, stream: u32, domain: DomainId) -> RhetResult<()> {
        TranslationState::attach(self, stream, domain)
    }

    fn detach(&self, stream: u32) -> RhetResult<()> {
        TranslationState::detach(self, stream)
    }

    fn map(
        &self,
        domain: DomainId,
        iova_start: u64,
        iova_end: u64,
        pa_start: u64,
        perms: IommuPerms,
    ) -> RhetResult<()> {
        self.map_in_domain(domain, iova_start, iova_end, pa_start, perms)
    }

    fn unmap(&self, domain: DomainId, iova_start: u64, iova_end: u64) {
        self.unmap_in_domain(domain, iova_start, iova_end);
    }

    fn translate(&self, stream: u32, iova: u64, len: u64, access: IommuAccess) -> RhetResult<u64> {
        TranslationState::translate(self, stream, iova, len, access)
    }

    fn reset_stream(&self, stream: u32) {
        TranslationState::reset_stream(self, stream);
    }

    fn clear(&self) {
        TranslationState::clear(self);
    }
}

fn mapping_contains(mapping: &Mapping, iova: u64, len: u64) -> bool {
    iova >= mapping.iova_start
        && iova
            .checked_add(len)
            .is_some_and(|end| end <= mapping.iova_end)
}

fn translate_domain_state(
    domain: &DomainState,
    iova: u64,
    len: u64,
    access: IommuAccess,
) -> Option<u64> {
    // Common case: the first permitted mapping covering `iova` also covers
    // the whole request. The access-specific view finds it in O(log n).
    if let Some(index) = domain.first_mapping_segment(iova, access) {
        if let Some(mapping) = domain.mappings.get(index) {
            if mapping_contains(mapping, iova, len) && access.allowed(mapping.perms) {
                return mapping.pa_start.checked_add(iova - mapping.iova_start);
            }
        }
    }
    // Range crosses an earlier/later overlapping mapping boundary: fall back
    // to the insertion-order scan to preserve first-match semantics.
    translate_mappings(&domain.mappings, iova, len, access)
}

fn translate_mappings(
    mappings: &[Mapping],
    iova: u64,
    len: u64,
    access: IommuAccess,
) -> Option<u64> {
    mappings.iter().find_map(|mapping| {
        if mapping_contains(mapping, iova, len) && access.allowed(mapping.perms) {
            mapping.pa_start.checked_add(iova - mapping.iova_start)
        } else {
            None
        }
    })
}

fn violation(
    rule: &'static str,
    addr: u64,
    len: u64,
    access: IommuAccess,
    device: DeviceId,
    detail: String,
) -> Violation {
    Violation {
        rule,
        addr,
        size: size_for_len(len),
        kind: access.kind(),
        initiator: device.0,
        detail,
    }
}

fn size_for_len(len: u64) -> MemAccessSize {
    match len {
        1 => MemAccessSize::U8,
        2 => MemAccessSize::U16,
        4 => MemAccessSize::U32,
        8 => MemAccessSize::U64,
        16 => MemAccessSize::U128,
        _ => MemAccessSize::U8,
    }
}

/// One interrupt remap entry.
#[derive(Debug, Clone, Copy)]
struct RemapEntry {
    desc: MsiDesc,
    masked: bool,
}

/// MSI/X interrupt remap table keyed by `(device, index)`.
pub struct IrqRemapTable {
    state: Mutex<BTreeMap<(DeviceId, u32), RemapEntry>>,
    checker: Option<Arc<dyn Checker>>,
}

impl IrqRemapTable {
    /// Create an empty table (default deny).
    pub fn new() -> Self {
        Self {
            state: Mutex::new(BTreeMap::new()),
            checker: None,
        }
    }

    /// Create a table that reports invalid vectors to `checker`.
    pub fn with_checker(checker: Arc<dyn Checker>) -> Self {
        Self {
            state: Mutex::new(BTreeMap::new()),
            checker: Some(checker),
        }
    }

    /// Program an entry; an existing entry for the key is replaced.
    pub fn program(&self, device: DeviceId, index: u32, desc: MsiDesc) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        state.insert(
            (device, index),
            RemapEntry {
                desc,
                masked: false,
            },
        );
        Ok(())
    }

    /// Mask or unmask an entry.
    pub fn mask(&self, device: DeviceId, index: u32, masked: bool) -> RhetResult<()> {
        let mut state = self.state.lock_or_recover();
        let Some(entry) = state.get_mut(&(device, index)) else {
            drop(state);
            return Err(self.deny(vector_violation(
                "iommu_irq_unmapped",
                device,
                index,
                format!("device {} has no remap entry for vector {index}", device.0),
            )));
        };
        entry.masked = masked;
        Ok(())
    }

    /// Remove one entry.
    pub fn remove(&self, device: DeviceId, index: u32) {
        {
            let mut state = self.state.lock_or_recover();
            state.remove(&(device, index));
        }
    }

    /// Invalidate every entry of a device (FLR).
    pub fn invalidate_device(&self, device: DeviceId) {
        {
            let mut state = self.state.lock_or_recover();
            state.retain(|(attached, _), _| *attached != device);
        }
    }

    /// Remove all entries.
    pub fn clear(&self) {
        {
            let mut state = self.state.lock_or_recover();
            state.clear();
        }
    }

    /// Number of programmed entries.
    pub fn len(&self) -> usize {
        self.state.lock_or_recover().len()
    }

    /// Whether the table is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the device has any programmed entry.
    pub fn has_entries(&self, device: DeviceId) -> bool {
        self.state
            .lock_or_recover()
            .keys()
            .any(|(attached, _)| *attached == device)
    }

    /// Look up the remapped interrupt for `(device, index)`.
    pub fn lookup(&self, device: DeviceId, index: u32) -> RhetResult<MsiDesc> {
        let state = self.state.lock_or_recover();
        let Some(entry) = state.get(&(device, index)) else {
            drop(state);
            return Err(self.deny(vector_violation(
                "iommu_irq_unmapped",
                device,
                index,
                format!("device {} has no remap entry for vector {index}", device.0),
            )));
        };
        if entry.masked {
            let desc = entry.desc;
            drop(state);
            return Err(self.deny(vector_violation(
                "iommu_irq_masked",
                device,
                index,
                format!(
                    "device {} vector {index} is masked (target vector {})",
                    device.0, desc.vector
                ),
            )));
        }
        Ok(entry.desc)
    }

    fn deny(&self, violation: Violation) -> RhetError {
        let fallback = RhetError::AddressNotMapped(violation.addr);
        if let Some(checker) = &self.checker {
            if checker.mode() == CheckerMode::Off {
                return fallback;
            }
            if let Err(error) = checker.report(violation) {
                return error;
            }
        }
        fallback
    }
}

impl Default for IrqRemapTable {
    fn default() -> Self {
        Self::new()
    }
}

fn vector_violation(rule: &'static str, device: DeviceId, index: u32, detail: String) -> Violation {
    Violation {
        rule,
        addr: u64::from(index),
        size: MemAccessSize::U32,
        kind: MemAccessKind::Write,
        initiator: device.0,
        detail,
    }
}
