//! Shared runtime scaffolding for CPU JIT frontends.
//!
//! A translated block uses the fixed `extern "C"` ABI
//! `(state_ptr: I64, mem_ctx: I64) -> ()`: the first argument points to the
//! frontend's `#[repr(C)]` guest-state snapshot, the second to a
//! [`HelperContext`]. Frontends keep architecture-specific state and lowering
//! in their own crates.

use crate::host_backend::TcgHostBackend;
use crate::ir::CompiledBlock;
use cranelift_codegen::ir::types::I64;
use cranelift_codegen::ir::{AbiParam, Function, Signature, UserFuncName, Value};
use cranelift_frontend::FunctionBuilder;
use std::ffi::c_void;

/// Signature of the standard translated-block ABI.
pub fn block_signature(backend: &impl TcgHostBackend) -> Signature {
    let mut signature = Signature::new(backend.call_conv());
    signature.params.push(AbiParam::new(I64));
    signature.params.push(AbiParam::new(I64));
    signature
}

/// Create a block function with the standard ABI.
pub fn block_function(name: &str, backend: &impl TcgHostBackend) -> Function {
    Function::with_name_signature(UserFuncName::testcase(name), block_signature(backend))
}

/// Start the entry block and return `(state_ptr, mem_ctx)`.
pub fn begin_block(builder: &mut FunctionBuilder) -> (Value, Value) {
    let entry = builder.create_block();
    builder.append_block_params_for_function_params(entry);
    builder.switch_to_block(entry);
    builder.seal_block(entry);
    let params = builder.block_params(entry);
    (params[0], params[1])
}

/// `MemFlags` used for generated state/memory accesses.
pub fn memflags() -> cranelift_codegen::ir::MemFlagsData {
    cranelift_codegen::ir::MemFlagsData::new()
}

/// Invoke a compiled block with the given state and helper context.
///
/// # Safety
///
/// `block.code` must have been produced by a host backend for this frontend's
/// exact `#[repr(C)]` state and context layouts. `state` and `context` must
/// remain alive and exclusively borrowed for the call; generated code may
/// write through pointers stored inside them (for example a pointer to a
/// local FP-register array).
pub unsafe fn execute_block<State, Context>(
    block: &CompiledBlock,
    state: &mut State,
    context: &mut Context,
) {
    // SAFETY: the caller guarantees `block.code` is executable code compiled
    // by the host backend for this exact state/context ABI.
    let code: unsafe extern "C" fn(*mut State, *mut u8) = unsafe {
        std::mem::transmute::<*const u8, unsafe extern "C" fn(*mut State, *mut u8)>(block.code)
    };
    // SAFETY: the caller guarantees both pointers are live and exclusively
    // borrowed for the duration of the call.
    unsafe {
        code(state, context as *mut Context as *mut u8);
    }
}

/// Guest-memory load callback used by the shared helper trampoline.
pub type GuestLoadFn = fn(*mut u8, u64, usize, *mut u64) -> u64;
/// Guest-memory store callback used by the shared helper trampoline.
pub type GuestStoreFn = fn(*mut u8, u64, usize, u64, *mut u64) -> u64;
/// Cache-block zero callback (`cbo.zero`).
pub type GuestCboZeroFn = fn(*mut u8, u64, *mut u64) -> u64;

fn no_cbo_zero(_cpu: *mut u8, _base: u64, _fault: *mut u64) -> u64 {
    0
}

/// One chained-transition slot read by generated code and patched by the
/// runtime when the target block is resolved.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct ChainSlot {
    /// Host entry address of the target translation block (0 = unresolved).
    pub entry: u64,
    /// Engine code generation that patched this slot.
    pub generation: u64,
    /// Target block instruction count, used for exact budget checks.
    pub insn_count: u64,
    /// Target guest PC (checked by indirect/return inline caches).
    pub target_pc: u64,
}

/// Byte size of one [`ChainSlot`] table entry.
pub const CHAIN_SLOT_SIZE: i64 = std::mem::size_of::<ChainSlot>() as i64;
/// Offset of [`ChainSlot::entry`].
pub const CHAIN_SLOT_ENTRY_OFFSET: i32 = 0;
/// Offset of [`ChainSlot::generation`].
pub const CHAIN_SLOT_GENERATION_OFFSET: i32 = 8;
/// Offset of [`ChainSlot::insn_count`].
pub const CHAIN_SLOT_INSNS_OFFSET: i32 = 16;
/// Offset of [`ChainSlot::target_pc`].
pub const CHAIN_SLOT_TARGET_PC_OFFSET: i32 = 24;
/// Number of associative target slots owned by one indirect-exit block
/// (JALR/return inline cache).
pub const CHAIN_INDIRECT_SLOTS: u32 = 4;

/// HelperContext offsets for the V2 chaining dispatch state.
pub const HELPER_CHAIN_SLOTS_OFFSET: i32 = 56;
pub const HELPER_CHAIN_GENERATION_OFFSET: i32 = 64;
pub const HELPER_CHAIN_NEXT_ENTRY_OFFSET: i32 = 72;
pub const HELPER_CHAIN_STEPS_OFFSET: i32 = 80;
pub const HELPER_CHAIN_IRQ_STEPS_OFFSET: i32 = 88;
pub const HELPER_CHAIN_MISS_SLOT_OFFSET: i32 = 96;
pub const HELPER_CHAIN_MISS_PC_OFFSET: i32 = 104;

/// Context passed to generated code as its second argument.
///
/// The generated code loads `read_tlb`/`write_tlb` and `fault` at fixed
/// offsets; frontends must keep these fields and offsets stable.
#[repr(C)]
pub struct HelperContext {
    /// Frontend-owned CPU state pointer the callbacks cast back.
    pub cpu_ptr: *mut u8,
    /// Guest load callback; writes the fault flag through its last argument.
    pub load_fn: GuestLoadFn,
    /// Guest store callback; writes the fault flag through its last argument.
    pub store_fn: GuestStoreFn,
    /// Fast-TLB read table, or null when the frontend has no fast TLB.
    pub read_tlb: *mut c_void,
    /// Fast-TLB write table, or null when unused.
    pub write_tlb: *mut c_void,
    /// Reset to 0 before every memory helper call; callbacks set non-zero to
    /// report a guest fault to the generated block.
    pub fault: u64,
    /// Cache-block zero callback; a no-op for frontends without CMO.
    pub cbo_zero_fn: GuestCboZeroFn,
    /// Base of the chaining slot table, or null when the frontend has no
    /// chaining support.
    pub chain_slots: *mut u8,
    /// Current code generation for chain slot validation (0 disables chaining
    /// for this dispatch).
    pub chain_generation: u64,
    /// Next block entry returned by a chained exit (0 = return to runtime).
    pub chain_next_entry: u64,
    /// Remaining instruction budget for the current chained run (decremented
    /// by each block-end exit with its retired instruction count).
    pub chain_steps: u64,
    /// Remaining instructions before the next interrupt-check boundary.
    pub chain_irq_steps: u64,
    /// Slot index + 1 when the last block-end exit missed its chain slot,
    /// else 0.
    pub chain_miss_slot: u64,
    /// Expected target pc for [`Self::chain_miss_slot`] (0 when none).
    pub chain_miss_pc: u64,
}

impl HelperContext {
    /// Create a context with no fast-TLB tables and a no-op CBO callback.
    pub fn new(cpu_ptr: *mut u8, load_fn: GuestLoadFn, store_fn: GuestStoreFn) -> Self {
        Self {
            cpu_ptr,
            load_fn,
            store_fn,
            read_tlb: std::ptr::null_mut(),
            write_tlb: std::ptr::null_mut(),
            fault: 0,
            cbo_zero_fn: no_cbo_zero,
            chain_slots: std::ptr::null_mut(),
            chain_generation: 0,
            chain_next_entry: 0,
            chain_steps: 0,
            chain_irq_steps: 0,
            chain_miss_slot: 0,
            chain_miss_pc: 0,
        }
    }
}

const _: () = {
    assert!(std::mem::offset_of!(HelperContext, read_tlb) == 24);
    assert!(std::mem::offset_of!(HelperContext, write_tlb) == 32);
    assert!(std::mem::offset_of!(HelperContext, fault) == 40);
    assert!(std::mem::offset_of!(HelperContext, cbo_zero_fn) == 48);
    assert!(std::mem::offset_of!(HelperContext, chain_slots) == 56);
    assert!(std::mem::offset_of!(HelperContext, chain_generation) == 64);
    assert!(std::mem::offset_of!(HelperContext, chain_next_entry) == 72);
    assert!(std::mem::offset_of!(HelperContext, chain_steps) == 80);
    assert!(std::mem::offset_of!(HelperContext, chain_irq_steps) == 88);
    assert!(std::mem::offset_of!(HelperContext, chain_miss_slot) == 96);
    assert!(std::mem::offset_of!(HelperContext, chain_miss_pc) == 104);
    assert!(std::mem::offset_of!(ChainSlot, entry) == 0);
    assert!(std::mem::offset_of!(ChainSlot, generation) == 8);
    assert!(std::mem::offset_of!(ChainSlot, insn_count) == 16);
    assert!(std::mem::offset_of!(ChainSlot, target_pc) == 24);
    assert!(std::mem::size_of::<ChainSlot>() == 32);
};

/// Shared `extern "C"` guest-load trampoline (`helper_load`).
pub extern "C" fn helper_load(ctx_ptr: *mut u8, addr: u64, size: u64) -> u64 {
    // SAFETY: generated code passes the `mem_ctx` pointer from the block ABI,
    // which points to the live HelperContext owned by the caller.
    let ctx = unsafe { &mut *(ctx_ptr as *mut HelperContext) };
    let load_fn = ctx.load_fn;
    let cpu_ptr = ctx.cpu_ptr;
    ctx.fault = 0;
    // SAFETY: `fault` is a valid out-slot for the duration of this call and
    // the callback only accesses state through `cpu_ptr`.
    load_fn(cpu_ptr, addr, size as usize, &mut ctx.fault)
}

/// Shared `extern "C"` guest-store trampoline (`helper_store`).
pub extern "C" fn helper_store(ctx_ptr: *mut u8, addr: u64, size: u64, value: u64) -> u64 {
    // SAFETY: same contract as `helper_load`.
    let ctx = unsafe { &mut *(ctx_ptr as *mut HelperContext) };
    let store_fn = ctx.store_fn;
    let cpu_ptr = ctx.cpu_ptr;
    ctx.fault = 0;
    // SAFETY: same contract as `helper_load`.
    store_fn(cpu_ptr, addr, size as usize, value, &mut ctx.fault)
}

/// Shared `extern "C"` cache-block-zero trampoline (`helper_cbo_zero`).
pub extern "C" fn helper_cbo_zero(ctx_ptr: *mut u8, base: u64) -> u64 {
    // SAFETY: same contract as `helper_load`.
    let ctx = unsafe { &mut *(ctx_ptr as *mut HelperContext) };
    let cbo_zero_fn = ctx.cbo_zero_fn;
    let cpu_ptr = ctx.cpu_ptr;
    ctx.fault = 0;
    let mut fault = 0u64;
    // SAFETY: `fault` is a valid out-slot and the callback only accesses
    // state through `cpu_ptr`.
    let ret = cbo_zero_fn(cpu_ptr, base, &mut fault);
    ctx.fault = fault;
    ret
}

/// Build a `Vec<HelperSymbol>` with compact helper registration syntax.
#[macro_export]
macro_rules! helper_symbols {
    ($($name:literal => $func:path : ($($param:expr),* $(,)?) -> ($($ret:expr),* $(,)?)),* $(,)?) => {
        ::std::vec![$(
            $crate::host_backend::HelperSymbol {
                name: $name,
                params: &[$($param),*],
                returns: &[$($ret),*],
                address: $func as *const u8,
            },
        )*]
    };
}

/// Assert generated-code field offsets against a `#[repr(C)]` state struct.
#[macro_export]
macro_rules! assert_state_offsets {
    ($state:ty; $($field:ident => $offset:expr),* $(,)?) => {
        const _: () = {
            $(assert!(::std::mem::offset_of!($state, $field) == $offset);)*
        };
    };
}
