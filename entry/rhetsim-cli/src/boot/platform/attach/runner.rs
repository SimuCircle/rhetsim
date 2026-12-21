//! Boot platform attachment orchestration.

use super::super::*;
use super::children::{attach_children, ChildAttachment};
use super::root::attach_root;
use rhetsim_core::sync::MutexExt;

pub(super) fn attach_boot(
    built: &mut BuiltPlatform,
    expanded: &ExpandedManifest,
    prep: &Arc<PreparedBoot>,
    buffers: &Arc<Mutex<OutputBuffers>>,
    shared: &Arc<Mutex<BootShared>>,
    timeline: Option<rhetsim_core::time::TimelineHandle>,
) -> Result<(), String> {
    {
        let mut shared = shared.lock_or_recover();
        shared.hooks.begin_boot();
        shared.timeline = timeline.clone();
        shared.pending_exit = None;
        shared.last_request = None;
        shared.exit_delivered = false;
    }

    let root = attach_root(built, expanded, prep, buffers, shared, timeline.clone())?;
    let ChildAttachment {
        scopes: child_scopes,
        uarts: child_uarts,
        timers: child_hook_timers,
    } = attach_children(built, expanded, prep, buffers, &root, timeline)?;

    let hooks = BootPlatformHooks {
        prep: Arc::clone(prep),
        shared: Arc::clone(shared),
        buffers: Arc::clone(buffers),
        root_scope: root.root_scope,
        child_scopes,
        hook_deadline: root.hook_deadline,
        child_halted_logged: vec![false; prep.active_children.len()],
        root_stop: root.root_stop,
        root_uart: root.root_uart,
        aux_uart: root.aux_uart,
        child_uarts,
        child_timers: child_hook_timers,
        timer: root.root_timer,
        exit_sinks: root.exit_sinks,
        timing: root.timing,
        metrics_units: root.metrics_units,
        profile_devices: root.profile_devices,
        dump_dram: Some(root.root_dram_host),
        dump_base: root.root_dram_base,
        slots_next_action: 0,
        uart_input_sent: false,
        aux_input_sent: false,
        timed_uart_sent: vec![false; prep.console.timed_uart_inputs.len()],
        timed_aux_sent: vec![false; prep.console.timed_aux_inputs.len()],
        child_input_sent: vec![false; prep.console.child_uart_inputs.len()],
        child_scans: vec![0; prep.active_children.len()],
        dump_done: false,
        device_error: root.device_error,
    };
    built.hooks = Some(Box::new(hooks));
    Ok(())
}
