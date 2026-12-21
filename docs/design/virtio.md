# Virtio 传输与队列健壮性设计决策

> 状态：设计决策 · 2026-12-20
>
> 本文记录 split-virtqueue 引擎、现代 virtio-pci/virtio-mmio 传输、feature/status
> 协商、ACCESS_PLATFORM 翻译门控与设备长度上限的契约；对应 VIRTIO-ROBUST
> 收口。
>
> 相关文档：`docs/design/memory-dma-iommu.md`、`docs/design/interrupt.md`、
> `docs/design/runtime-safety.md`。

## 1. 队列大小与 ring 几何（VQ-GEOM1）

- queue size 必须非零、为 2 的幂、且不超过该队列的 `num_max`（现代
  virtio-pci/virtio-mmio 默认与上限均为 128；引擎硬上限
  `VIRTQUEUE_MAX_SIZE = 32768`）。非法写入被忽略，非法大小不能 enable
  queue；reset 恢复默认大小与未就绪状态。
- 生效的 desc/avail/used 地址必须非零且满足 split-virtqueue 对齐：
  desc 16 字节对齐、avail 2 字节对齐、used 4 字节对齐；三个 ring 的完整
  字节范围（`desc + size*16`、`avail + 4 + size*2`、`used + 4 + size*8`）
  必须不溢出 u64。非法几何使本次处理成为 no-op，不 panic、不越界访问。
- 描述符 head/next 必须在 `size` 内；每个描述符 `addr + len` 必须不溢出；
  链长受 `min(size, VIRTQUEUE_MAX_CHAIN=64)` 限制（循环链按超长拒绝）；
  间接描述符（`VIRTQ_DESC_F_INDIRECT`）当前显式拒绝。

## 2. 坏链与后端错误完成（VQ-ERR1）

- 坏描述符链、后端 `Ok(None)` 之外的错误都不再让队列永久 wedge：每个
  可用项都被发布到 used ring 并推进 `last_avail`，后续可用项继续处理。
- 后端返回 `Err` 时，若链中最后一个可写描述符非空，则向该描述符写入
  通用错误状态字节 `1`（`len >= 4` 时位于 `len - 4`，否则位于起始字节），
  used length 为 1；找不到可写状态字节或写状态失败时 used length 为 0。
- 无法解析出完整链（head/next 越界、循环、地址溢出、间接描述符）时
  used length 为 0，仍发布 used 项并推进队列；后端不会被调用。
- 后端 `Ok(None)` 保留该可用项（例如 RX 暂无包），停止本轮处理并等待
  下一次通知。

## 3. used ring 发布顺序与错误（VQ-ORDER1）

- 发布一项完成时先读取 `used.idx`，写入对应 used entry
  `{ head, len }`，执行 release fence，再更新 `used.idx`，最后执行
  seqcst fence。
- 任一次 guest 内存读取/写入失败都不更新 `last_avail` 且立即停止本轮，
  下次通知会重试；不会出现 entry 未写却推进 idx 或推进 `last_avail` 的
  状态。
- 队列只在状态同时包含 `FEATURES_OK` 与 `DRIVER_OK` 时处理通知/RX
  轮询；reset 清零状态。

## 4. Feature 协商与设备状态（VQ-FEAT1）

- 现代传输要求驱动选择的 feature 是设备提供集合的子集，且必须包含
  `VIRTIO_F_VERSION_1`；否则 `FEATURES_OK` 被清除。
- 传输在驱动写 `FEATURES_OK` 时调用 `VirtioBackend::negotiate_features`，
  后端收到协商后的完整掩码；默认实现校验上述子集与 VERSION_1 要求，
  包装器（如 ACCESS_PLATFORM）与设备可覆写以记录协商状态或拒绝组合。
- `DRIVER_OK` 不能在没有 `FEATURES_OK` 的情况下成立；写 status=0 复位
  设备并清除驱动 feature 选择与后端协商状态。
- `VIRTIO_F_EVENT_IDX` 常量纳入 feature 掩码与协商校验：仅当后端显式
  提供该 feature 时驱动才能选择；内置设备默认不提供。传输当前对
  EVENT_IDX 采用保守语义（每次完成仍发中断，不读取 used_event/写
  avail_event），不影响未协商该 feature 的设备行为。

## 5. ACCESS_PLATFORM 与条件翻译（VQ-AP1）

- 挂接 virtio-iommu 的 endpoint 由 `AccessPlatformBackend` 对外提供
  `VIRTIO_F_ACCESS_PLATFORM` feature；驱动未协商该 feature 时，传输与
  后端使用未翻译的 identity guest memory 视图；只有协商
  `VIRTIO_F_ACCESS_PLATFORM` 后才使用经 IOMMU 翻译的 `DmaPortGuestMem`。
- 包装器协商时先按自身 feature 集合校验，再把去掉/保留 ACCESS_PLATFORM
  的掩码转发内层后端；reset 清除协商状态回到 identity。
- DPU inner virtio-blk 在配置了平台 IOMMU 时**强制**翻译描述符地址：不提供
  identity 旁路，也不依赖 `VIRTIO_F_ACCESS_PLATFORM` 协商位（设备仍声明该
  feature）；描述符按自身 `VIRTQ_DESC_F_WRITE` 标志选择翻译方向
  （device-writable 为 Write，其余为 Read），翻译失败使请求返回错误；reset 清除内层 fallback
  状态，不恢复 identity。未配置平台 IOMMU 时走 fallback guest 视图。
- DPU inner virtio-blk 的 `SramVirtioBlk` 校验请求头为 device-readable 且
  `len >= 16`、device-writable status 描述符位于头之后且非空；畸形链返回
  错误交由传输按 VQ-ERR1 完成而不是 panic。
- DPU inner virtio service 命令通道为异步 pending/poll 状态机：`submit`
  写入命令后返回 pending，由 virtio-pci host poll 重试并发布 used ring；
  超时基于内部模拟时间源，不在 MMIO/持锁路径使用墙钟等待。

## 6. 设备长度上限与宿主 RX 有界队列（VQ-CAP1）

- virtio-net TX：单个可读描述符与整包总长均不得超过
  `65535 + VIRTIO_NET_HDR_LEN`；超限返回错误由传输按 VQ-ERR1 完成。
- virtio-console TX：单个可读描述符不得超过 1 MiB；RX 保持 1 MiB 上限。
- virtio-iommu：单个描述符与整条请求总长不超过 1 MiB；status 描述符
  `len < 4` 拒绝，`write_addr + (write_len - 4)` 使用 checked_add；
  MAP/UNMAP 的 `virt_end_inclusive = u64::MAX` 返回 INVAL 而非饱和。
- virtio-net 所有宿主侧 RX 帧队列（loopback、socket、TAP、slirp）统一
  使用有界队列 `MAX_RX_QUEUE = 1024`；超过 65535 字节的帧丢弃。

## 7. 决策摘要

| 决策 | 内容 |
|---|---|
| VQ-GEOM1 | queue size 2 的幂且 <= num_max；ring 对齐/范围/溢出校验；head/next 越界、循环、间接描述符拒绝 |
| VQ-ERR1 | 坏链/后端错误发布 used 项并推进，错误状态字节写入最后可写描述符，队列不 wedge |
| VQ-ORDER1 | entry -> release fence -> used.idx -> seqcst fence；写失败不推进 last_avail |
| VQ-FEAT1 | FEATURES_OK 校验子集+VERSION_1 并通知后端；DRIVER_OK 依赖 FEATURES_OK；EVENT_IDX 仅按提供位协商 |
| VQ-AP1 | 通用 endpoint 未协商 ACCESS_PLATFORM 使用 identity 视图，协商后启用翻译路径；DPU inner virtio-blk 有平台 IOMMU 时强制按描述符方向翻译 |
| VQ-CAP1 | net/console/iommu 描述符与请求上限；宿主 RX 队列统一 1024 上限 |
