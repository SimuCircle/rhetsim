# ip-model 插件 ABI v0.1 草案归档

> 历史设计稿，已被 `docs/architecture/component-kit-abi.md` 取代；
> 保留用于追溯早期设计。

## 5. 插件 ABI v0.1（草案）

Rust 没有稳定 ABI，插件边界必须是纯 C；跨边界只传 plain data。插件内部
可以用 Rust/C/C++ 编写，Rust 作者通过 `rhetsim-plugin` crate 包装，C/C++
作者直接用头文件。

```c
/* rhetsim_plugin.h — ABI v1（草案，不是最终接口） */
#define RHETSIM_PLUGIN_ABI 1

typedef struct RhHostApi {
    uint32_t abi_version;
    void   (*log)(int level, const char *msg);
    uint64_t (*now_ns)(void *ctx);          /* 确定性时钟 */
    void   (*trace_emit)(void *ctx, uint32_t kind, const char *json);
} RhHostApi;

typedef struct RhUnitVTable {
    const char *kind;
    const char *version;
    uint32_t    caps;
    const char *schema_json;

    void     *(*create)(const char *id, const char *config_json);
    void      (*destroy)(void *unit);
    int       (*realize)(void *unit, RhRealizeCtx *ctx);
    int       (*reset)(void *unit);
    uint64_t  (*mmio_read)(void *unit, uint64_t addr, unsigned size);
    void      (*mmio_write)(void *unit, uint64_t addr, unsigned size,
                            uint64_t value);
    void      (*irq_set)(void *unit, uint32_t line, int level);
    /* DMA / timing / snapshot 能力按 caps 协商，v1 先做 MMIO+IRQ */
} RhUnitVTable;

const RhUnitVTable *rhetsim_plugin_register(uint32_t host_abi,
                                            const RhHostApi *host,
                                            uint32_t *count);
```

边界规则（必须定死，不随版本变化）：

| 问题 | 规则 |
|---|---|
| 版本协商 | 插件声明 ABI 版本，宿主不兼容直接拒绝（vermagic 类比） |
| 内存所有权 | 插件分配的对象由插件销毁函数释放；配置以 JSON 字符串传入 |
| panic/异常 | 宿主在入口和每次回调兜住；插件不得让异常穿过 C 边界 |
| 线程安全 | `Unit` 会被 MTTCG 多 hart 线程调用，插件必须声明并满足 |
| 卸载 | 引用计数为零才允许卸载；活实例存在时返回 `busy` |
| 确定性 | 时间/随机必须走宿主句柄，不得直接读宿主墙钟 |
| 信任模型 | 加载 `.so` 即任意代码执行；社区生态靠信任，商业分发可加签名 |
| 性能 | MMIO 热路径一次 C vtable 间接调用，与 trait object 同量级 |

