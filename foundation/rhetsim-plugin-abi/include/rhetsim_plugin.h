/*
 * RhetSim dynamic component plugin ABI v1.
 *
 * All entry points are `extern "C"` and must not unwind. Strings are
 * borrowed (pointer, length) UTF-8 views; a null pointer with length 0 is
 * empty. Host-side Rust conversions (`RhStr::to_str`/`to_string_lossy`)
 * copy into owned values, so no reference outlives the host call; the
 * plugin must keep the pointed-to bytes valid until the call returns.
 * an empty string. Host callbacks only write an `RhErrorV1` in place when
 * the pointer is the host-owned buffer for the active call; arbitrary error
 * pointers are never dereferenced and only the return code is authoritative.
 * `RhHostUnitV1.userdata` is an opaque host-owned token resolved through the
 * live host registry; plugins must not dereference or manufacture it.
 */
#ifndef RHETSIM_PLUGIN_H
#define RHETSIM_PLUGIN_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define RH_PLUGIN_ABI_MAJOR 1u
#define RH_PLUGIN_ABI_MINOR 0u
#define RH_PLUGIN_ENTRY_SYMBOL "rh_plugin_entry_v1"

/* Host bounds on plugin-controlled text/DMA/error lengths. */
#define RH_MAX_TEXT_BYTES (1024u * 1024u)
#define RH_MAX_DMA_BYTES (64u * 1024u * 1024u)
#define RH_MAX_ERROR_BYTES 4096u
#define RH_MAX_CLASS_DESC_BYTES (64u * 1024u)

#define RH_OK 0
#define RH_ERR_INVALID_ARG 1
#define RH_ERR_INVALID_CONFIG 2
#define RH_ERR_NOT_SUPPORTED 3
#define RH_ERR_PANIC 4
#define RH_ERR_INTERNAL 5
#define RH_ERR_ADDRESS 6
#define RH_ERR_IRQ 7
#define RH_ERR_DMA 8
#define RH_ERR_CLOCK 9
#define RH_ERR_VERSION 10
#define RH_ERR_BUSY 11
#define RH_ERR_INVALID_STATE 12

#define RH_LOG_ERROR 0u
#define RH_LOG_WARN 1u
#define RH_LOG_INFO 2u
#define RH_LOG_DEBUG 3u
#define RH_LOG_TRACE 4u

#define RH_CATEGORY_CPU 0u
#define RH_CATEGORY_ACCELERATOR 1u
#define RH_CATEGORY_MEMORY 2u
#define RH_CATEGORY_INTERRUPT_CONTROLLER 3u
#define RH_CATEGORY_IO 4u
#define RH_CATEGORY_BUS 5u
#define RH_CATEGORY_CACHE 6u
#define RH_CATEGORY_STORAGE 7u
#define RH_CATEGORY_NET 8u
#define RH_CATEGORY_CHAR 9u
#define RH_CATEGORY_MISC 10u

#define RH_ROLE_MMIO_DEVICE (1u << 0)
#define RH_ROLE_IRQ_SOURCE (1u << 1)
#define RH_ROLE_IRQ_SINK (1u << 2)
#define RH_ROLE_DMA_INITIATOR (1u << 3)
#define RH_ROLE_EXECUTABLE (1u << 4)
#define RH_ROLE_MEMORY (1u << 5)
#define RH_ROLE_COMPOSITE (1u << 6)
#define RH_ROLE_TIMING_MODEL (1u << 7)
#define RH_ROLES_SUPPORTED_V1 (RH_ROLE_MMIO_DEVICE | RH_ROLE_IRQ_SOURCE | RH_ROLE_DMA_INITIATOR | RH_ROLE_MEMORY)

#define RH_CAP_EXECUTABLE (1u << 0)
#define RH_CAP_ADDRESSABLE (1u << 1)
#define RH_CAP_IRQ_SOURCE (1u << 2)
#define RH_CAP_IRQ_SINK (1u << 3)
#define RH_CAP_COMPOSITE (1u << 4)
#define RH_CAP_DEBUGGABLE (1u << 5)
#define RH_CAP_SNAPSHOTTABLE (1u << 6)
#define RH_CAP_TRANSACTIONAL (1u << 7)
#define RH_CAP_TIMED (1u << 8)
#define RH_CAPS_SUPPORTED_V1 (RH_CAP_ADDRESSABLE | RH_CAP_IRQ_SOURCE)

/* ABI v1 loader accepts only RH_FIDELITY_FUNCTIONAL; the remaining fidelity
 * bits are reserved for ABI v2 and rejected at load time. */
#define RH_FIDELITY_FUNCTIONAL (1u << 0)
#define RH_FIDELITY_ANALYTICAL (1u << 1)
#define RH_FIDELITY_LOOSE (1u << 2)
#define RH_FIDELITY_APPROXIMATE (1u << 3)
#define RH_FIDELITY_CYCLE_ACCURATE (1u << 4)

#define RH_CONCURRENCY_THREAD_SAFE 1u
#define RH_CONCURRENCY_HOST_LOCKED 2u
#define RH_CONCURRENCY_SINGLE_THREAD 3u

typedef struct RhStr {
    const char *data;
    size_t len;
} RhStr;

typedef struct RhErrorV1 {
    int32_t code;
    char *message;
    size_t message_capacity;
    size_t message_length;
} RhErrorV1;

typedef struct RhHostApiV1 {
    uint32_t struct_size;
    uint32_t abi_major;
    uint32_t abi_minor;
    void (*log)(uint32_t level, RhStr message);
} RhHostApiV1;

typedef struct RhHostUnitV1 {
    uint32_t struct_size;
    uint32_t abi_major;
    uint32_t abi_minor;
    void *userdata;
    uint64_t (*now_ns)(void *userdata);
    void (*trace_emit)(void *userdata, RhStr category, RhStr message);
    /* DMA callbacks require class role RH_ROLE_DMA_INITIATOR. The host binds a
     * boundary DmaPort named "<qualified-unit-id>.dma" when present; if any DMA
     * port or translation domain exists without a matching port, realize fails
     * closed. Identity MemBus fallback is allowed only without such boundaries. */
    int32_t (*dma_read)(void *userdata, uint64_t addr, uint8_t *buf, size_t len, RhErrorV1 *err);
    int32_t (*dma_write)(void *userdata, uint64_t addr, const uint8_t *data, size_t len, RhErrorV1 *err);
    int32_t (*irq_set)(void *userdata, uint32_t line, uint32_t level, RhErrorV1 *err);
} RhHostUnitV1;

typedef struct RhUnitOpsV1 {
    uint32_t struct_size;
    void *(*create)(RhStr id, RhStr config_json, const RhHostUnitV1 *host, RhErrorV1 *err);
    void (*destroy)(void *unit);
    int32_t (*validate_config)(RhStr config_json, RhErrorV1 *err);
    int32_t (*realize)(void *unit, RhErrorV1 *err);
    int32_t (*reset)(void *unit, RhErrorV1 *err);
    int32_t (*mmio_read)(void *unit, uint64_t offset, uint32_t size, uint64_t *value_out, RhErrorV1 *err);
    int32_t (*mmio_write)(void *unit, uint64_t offset, uint32_t size, uint64_t value, RhErrorV1 *err);
    uint64_t (*mmio_size)(void *unit);
} RhUnitOpsV1;

typedef struct RhClassDescV1 {
    uint32_t struct_size;
    uint32_t abi_major;
    uint32_t abi_minor;
    RhStr kind;
    RhStr version;
    uint32_t category;
    uint32_t roles;
    uint32_t caps;
    uint32_t fidelities;
    uint32_t singleton;
    uint32_t concurrency;
    RhStr config_schema;
    RhStr irq_ports;
    const RhUnitOpsV1 *ops;
    /* Optional JSON array of profile descriptors; append-only extension. */
    RhStr profiles;
} RhClassDescV1;

typedef struct RhPluginV1 {
    uint32_t struct_size;
    uint32_t abi_major;
    uint32_t abi_minor;
    RhStr name;
    RhStr version;
    uint32_t class_count;
    const RhClassDescV1 *classes;
} RhPluginV1;

typedef const RhPluginV1 *(*rh_plugin_entry_v1_fn)(const RhHostApiV1 *host, RhErrorV1 *err);
const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err);

#ifdef __cplusplus
}
#endif

#endif /* RHETSIM_PLUGIN_H */
