/*
 * RhetSim ABI v1 dynamic plugin template: memory-mapped timer.
 *
 * Build from the simulator repository root:
 *   cc -shared -fPIC -std=c11 -I foundation/rhetsim-plugin-abi/include \
 *      templates/plugin-timer-c/timer_plugin.c -o librhetsim-timer-c.so
 *
 * Load with: rhetsim-cli --plugin ./librhetsim-timer-c.so --list-units
 */
#include "rhetsim_plugin.h"

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define TIMER_KIND "template-plugin-timer-c"
#define TIMER_CTRL 0x00u
#define TIMER_STATUS 0x04u
#define TIMER_COUNT 0x08u
#define TIMER_PERIOD 0x0cu
#define TIMER_MMIO_SIZE 0x100u
#define DEFAULT_PERIOD_NS 1000u

#define RH_STR_LITERAL(value) { (value), sizeof(value) - 1 }

static const char CONFIG_SCHEMA[] =
    "{\"$schema\":\"http://json-schema.org/draft-07/schema#\","
    "\"title\":\"TimerConfig\",\"type\":\"object\","
    "\"properties\":{\"period_ns\":{\"type\":\"integer\",\"default\":1000}},"
    "\"additionalProperties\":false}";

typedef struct TimerUnit {
    RhHostUnitV1 host;
    uint64_t ctrl;
    uint64_t period;
    uint64_t deadline_ns;
    uint32_t enabled;
    uint32_t last_irq;
} TimerUnit;

static int set_error(RhErrorV1 *err, int code, const char *message) {
    if (err != NULL) {
        err->code = code;
        err->message_length = 0;
        if (err->message != NULL && err->message_capacity > 0 && message != NULL) {
            size_t len = strlen(message);
            size_t copy = len < err->message_capacity ? len : err->message_capacity;
            memcpy(err->message, message, copy);
            err->message_length = copy;
        }
    }
    return code;
}

static const char *skip_ws(const char *cursor, const char *end) {
    while (cursor < end &&
           (*cursor == ' ' || *cursor == '\t' || *cursor == '\n' || *cursor == '\r')) {
        cursor++;
    }
    return cursor;
}

/* Minimal parser for the timer config object: {} or {"period_ns": N}. */
static int parse_config(RhStr view, uint64_t *period_out, RhErrorV1 *err) {
    if (view.len >= 512 || (view.len > 0 && view.data == NULL)) {
        return set_error(err, RH_ERR_INVALID_CONFIG, "config too large or invalid");
    }
    char buffer[512];
    if (view.len > 0) {
        memcpy(buffer, view.data, view.len);
    }
    buffer[view.len] = '\0';
    const char *cursor = buffer;
    const char *end = buffer + view.len;
    uint64_t period = DEFAULT_PERIOD_NS;
    cursor = skip_ws(cursor, end);
    if (cursor >= end || *cursor != '{') {
        return set_error(err, RH_ERR_INVALID_CONFIG, "config must be a JSON object");
    }
    cursor++;
    cursor = skip_ws(cursor, end);
    if (cursor < end && *cursor == '}') {
        cursor++;
    } else {
        if (cursor >= end || *cursor != '"') {
            return set_error(err, RH_ERR_INVALID_CONFIG, "expected field name");
        }
        cursor++;
        const char *key_start = cursor;
        while (cursor < end && *cursor != '"') {
            cursor++;
        }
        if (cursor >= end) {
            return set_error(err, RH_ERR_INVALID_CONFIG, "unterminated field name");
        }
        size_t key_len = (size_t)(cursor - key_start);
        cursor++;
        if (key_len != strlen("period_ns") ||
            memcmp(key_start, "period_ns", key_len) != 0) {
            return set_error(err, RH_ERR_INVALID_CONFIG, "unknown field");
        }
        cursor = skip_ws(cursor, end);
        if (cursor >= end || *cursor != ':') {
            return set_error(err, RH_ERR_INVALID_CONFIG, "expected ':' after period_ns");
        }
        cursor++;
        cursor = skip_ws(cursor, end);
        if (cursor >= end || *cursor < '0' || *cursor > '9') {
            return set_error(err, RH_ERR_INVALID_CONFIG, "period_ns must be an integer");
        }
        uint64_t value = 0;
        while (cursor < end && *cursor >= '0' && *cursor <= '9') {
            value = value * 10u + (uint64_t)(*cursor - '0');
            cursor++;
        }
        period = value;
        cursor = skip_ws(cursor, end);
        if (cursor >= end || *cursor != '}') {
            return set_error(err, RH_ERR_INVALID_CONFIG, "expected '}' after period_ns");
        }
        cursor++;
    }
    cursor = skip_ws(cursor, end);
    if (cursor != end) {
        return set_error(err, RH_ERR_INVALID_CONFIG, "trailing characters after config");
    }
    *period_out = period;
    return RH_OK;
}

static uint64_t mask_value(uint64_t value, uint32_t size, RhErrorV1 *err, int *ok) {
    *ok = 1;
    switch (size) {
        case 1: return value & 0xffu;
        case 2: return value & 0xffffu;
        case 4: return value & 0xffffffffu;
        case 8: return value;
        default:
            *ok = 0;
            set_error(err, RH_ERR_INVALID_ARG, "unsupported access size");
            return 0;
    }
}

static int sync_irq(TimerUnit *unit, RhErrorV1 *err) {
    uint64_t now = unit->host.now_ns(unit->host.userdata);
    uint32_t asserted = (uint32_t)(unit->enabled && now >= unit->deadline_ns);
    if (asserted != unit->last_irq) {
        char message[256];
        RhErrorV1 host_error;
        host_error.code = RH_OK;
        host_error.message = message;
        host_error.message_capacity = sizeof(message);
        host_error.message_length = 0;
        int code = unit->host.irq_set(
            unit->host.userdata, 0, asserted, &host_error);
        if (code != RH_OK) {
            char text[257];
            size_t len = host_error.message_length < sizeof(message)
                ? host_error.message_length
                : sizeof(message);
            memcpy(text, message, len);
            text[len] = '\0';
            return set_error(err, code, len > 0 ? text : "host irq_set failed");
        }
        unit->last_irq = asserted;
    }
    return RH_OK;
}

static void *timer_create(
    RhStr id,
    RhStr config_json,
    const RhHostUnitV1 *host,
    RhErrorV1 *err) {
    (void)id;
    if (host == NULL) {
        set_error(err, RH_ERR_INVALID_ARG, "null host API");
        return NULL;
    }
    uint64_t period = DEFAULT_PERIOD_NS;
    if (parse_config(config_json, &period, err) != RH_OK) {
        return NULL;
    }
    TimerUnit *unit = (TimerUnit *)calloc(1, sizeof(TimerUnit));
    if (unit == NULL) {
        set_error(err, RH_ERR_INTERNAL, "out of memory");
        return NULL;
    }
    unit->host = *host;
    unit->period = period;
    return unit;
}

static void timer_destroy(void *handle) {
    free(handle);
}

static int timer_validate_config(RhStr config_json, RhErrorV1 *err) {
    uint64_t period = DEFAULT_PERIOD_NS;
    return parse_config(config_json, &period, err);
}

static int timer_realize(void *handle, RhErrorV1 *err) {
    TimerUnit *unit = (TimerUnit *)handle;
    if (unit == NULL) {
        return set_error(err, RH_ERR_INVALID_ARG, "null unit handle");
    }
    unit->last_irq = 0;
    return RH_OK;
}

static int timer_reset(void *handle, RhErrorV1 *err) {
    TimerUnit *unit = (TimerUnit *)handle;
    if (unit == NULL) {
        return set_error(err, RH_ERR_INVALID_ARG, "null unit handle");
    }
    unit->enabled = 0;
    unit->ctrl = 0;
    unit->deadline_ns = 0;
    unit->period = DEFAULT_PERIOD_NS;
    unit->last_irq = 0;
    char message[256];
    RhErrorV1 host_error;
    host_error.code = RH_OK;
    host_error.message = message;
    host_error.message_capacity = sizeof(message);
    host_error.message_length = 0;
    int code = unit->host.irq_set(unit->host.userdata, 0, 0, &host_error);
    if (code != RH_OK) {
        return set_error(err, code, "host irq_set failed during reset");
    }
    return RH_OK;
}

static int timer_mmio_read(
    void *handle,
    uint64_t offset,
    uint32_t size,
    uint64_t *value_out,
    RhErrorV1 *err) {
    TimerUnit *unit = (TimerUnit *)handle;
    if (unit == NULL || value_out == NULL) {
        return set_error(err, RH_ERR_INVALID_ARG, "null unit handle or output");
    }
    uint64_t now = unit->host.now_ns(unit->host.userdata);
    uint64_t value = 0;
    switch (offset) {
        case TIMER_CTRL:
            value = unit->ctrl;
            break;
        case TIMER_STATUS:
            value = (uint64_t)(unit->enabled && now >= unit->deadline_ns);
            break;
        case TIMER_COUNT:
            if (unit->enabled) {
                uint64_t start = unit->deadline_ns >= unit->period
                    ? unit->deadline_ns - unit->period
                    : 0;
                value = now >= start ? now - start : 0;
            }
            break;
        case TIMER_PERIOD:
            value = unit->period;
            break;
        default:
            value = 0;
            break;
    }
    int ok = 0;
    value = mask_value(value, size, err, &ok);
    if (!ok) {
        return err != NULL ? err->code : RH_ERR_INVALID_ARG;
    }
    *value_out = value;
    int code = sync_irq(unit, err);
    return code == RH_OK ? RH_OK : code;
}

static int timer_mmio_write(
    void *handle,
    uint64_t offset,
    uint32_t size,
    uint64_t value,
    RhErrorV1 *err) {
    TimerUnit *unit = (TimerUnit *)handle;
    if (unit == NULL) {
        return set_error(err, RH_ERR_INVALID_ARG, "null unit handle");
    }
    int ok = 0;
    value = mask_value(value, size, err, &ok);
    if (!ok) {
        return err != NULL ? err->code : RH_ERR_INVALID_ARG;
    }
    uint64_t now = unit->host.now_ns(unit->host.userdata);
    switch (offset) {
        case TIMER_CTRL:
            unit->ctrl = value;
            unit->enabled = (uint32_t)(value & 1u);
            unit->deadline_ns = now + unit->period;
            break;
        case TIMER_PERIOD:
            unit->period = value;
            break;
        default:
            break;
    }
    return sync_irq(unit, err);
}

static uint64_t timer_mmio_size(void *handle) {
    (void)handle;
    return TIMER_MMIO_SIZE;
}

static const RhUnitOpsV1 TIMER_OPS = {
    .struct_size = (uint32_t)sizeof(RhUnitOpsV1),
    .create = timer_create,
    .destroy = timer_destroy,
    .validate_config = timer_validate_config,
    .realize = timer_realize,
    .reset = timer_reset,
    .mmio_read = timer_mmio_read,
    .mmio_write = timer_mmio_write,
    .mmio_size = timer_mmio_size,
};

static const RhClassDescV1 TIMER_CLASS = {
    .struct_size = (uint32_t)sizeof(RhClassDescV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .kind = RH_STR_LITERAL(TIMER_KIND),
    .version = RH_STR_LITERAL("0.1.0"),
    .category = RH_CATEGORY_IO,
    .roles = RH_ROLE_MMIO_DEVICE | RH_ROLE_IRQ_SOURCE,
    .caps = RH_CAP_ADDRESSABLE | RH_CAP_IRQ_SOURCE,
    .fidelities = RH_FIDELITY_FUNCTIONAL,
    .singleton = 0,
    .concurrency = RH_CONCURRENCY_HOST_LOCKED,
    .config_schema = RH_STR_LITERAL(CONFIG_SCHEMA),
    .irq_ports = RH_STR_LITERAL("irq"),
    .ops = &TIMER_OPS,
    .profiles = { 0 },
};

static const RhPluginV1 PLUGIN = {
    .struct_size = (uint32_t)sizeof(RhPluginV1),
    .abi_major = RH_PLUGIN_ABI_MAJOR,
    .abi_minor = RH_PLUGIN_ABI_MINOR,
    .name = RH_STR_LITERAL("template-plugin-timer-c"),
    .version = RH_STR_LITERAL("0.1.0"),
    .class_count = 1,
    .classes = &TIMER_CLASS,
};

const RhPluginV1 *rh_plugin_entry_v1(const RhHostApiV1 *host, RhErrorV1 *err) {
    if (host == NULL || host->abi_major != RH_PLUGIN_ABI_MAJOR) {
        set_error(err, RH_ERR_VERSION, "host ABI is incompatible with plugin");
        return NULL;
    }
    return &PLUGIN;
}
