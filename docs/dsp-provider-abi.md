# MoreMusic DSP Provider ABI (v1)

MoreMusic 支持从 `<config_dir>/dsp-providers/` 加载外部 DSP 动态库（`.dll` / `.so` / `.dylib`），
以可插拔方式**替代内置 31 段 EQ / 效果主链**（主链后的 limiter、true-peak limiter、dither
安全尾链仍然保留在 `mm-dsp::Chain` 中；外部引擎失败时自动回退内置链）。

- 头文件：`crates/mm-dsp-host/moremusic_dsp.h`
- 宿主 crate：`crates/mm-dsp-host`（workspace 中**唯一**允许 `unsafe` 的 crate，unsafe 仅集中在
  `loader.rs` / `host.rs`，其余业务 crate 保持 `#![forbid(unsafe_code)]`）
- 诊断命令：`moremusic --list-dsp-providers`、`moremusic --inspect-dsp <name|path>`
- 配置：`config.toml` 中 `[dsp] enabled = true`、`provider = "库文件名或 stem"`；
  设置页「外部 DSP 引擎」行可查看/启用/停用；加载或处理失败自动禁用并提示 + 日志
  （持久化禁用状态，并通过 `ExternalDspFailed { request_id, reason }` 通知界面；旧宿主在替换失败/被拒绝时卸载，不残留）。
- 插件必须声明 `flags & MM_DSP_FLAG_REPLACES_MAIN_CHAIN`；`flags = 0` 的库会被 `DspAdapter`
  拒绝并回退内置主链（`ExternalDspFailed` 原因含 `FLAG_REPLACES_MAIN_CHAIN`）。
- 采样率变化时宿主会重新加载插件库（`create` 以新采样率调用）并把缓存的空间 IR 线性重采样到新采样率；
  音频 feeder 线程不读磁盘，重载失败会禁用外部 DSP 并通知 `ExternalDspFailed`，缺少缓存 IR 时禁用空间音效并通知 `SpatialFailed`。

## 1. 导出符号

动态库必须导出且只依赖这一个入口（C 调用约定）：

```c
const MmDspPluginApi *moremusic_dsp_entry_v1(void);
```

返回指向**静态存储** `MmDspPluginApi` 的指针（库卸载前始终有效）。返回 `NULL`、
ABI 版本或结构大小不匹配、缺少必需函数指针、元数据非法（空名称、非 UTF-8、
`max_channels < 2`）都会导致宿主拒绝加载并在 `--inspect-dsp` 中给出中文错误。

## 2. 结构定义

字段顺序与 `moremusic_dsp.h`、`mm-dsp-host/src/abi.rs` 中 `#[repr(C)]` 结构严格一致：

```c
typedef struct MmDspPluginInfo {
    const char *name;
    const char *version;
    const char *vendor;
    uint32_t max_channels; /* >= 2 */
    uint32_t flags;        /* bit0 = MM_DSP_FLAG_REPLACES_MAIN_CHAIN */
} MmDspPluginInfo;

typedef struct MmDspPluginApi {
    uint32_t abi_version;  /* == 1 */
    uint32_t struct_size;  /* == sizeof(MmDspPluginApi) */
    const MmDspPluginInfo *info;
    void *(*create)(uint32_t sample_rate, uint32_t channels);
    void (*destroy)(void *handle);
    int32_t (*process)(void *handle, float *interleaved, uint32_t frames, uint32_t channels);
    int32_t (*set_parameter)(void *handle, const char *key, float value);
    int32_t (*get_parameter)(void *handle, const char *key, float *out_value);
    uint32_t (*latency_frames)(void *handle); /* 可空：NULL 视为 0 */
    void (*reset)(void *handle);
} MmDspPluginApi;
```

### 函数契约

| 函数 | 契约 |
| --- | --- |
| `create(sample_rate, channels)` | 返回不透明实例指针；失败返回 `NULL`。宿主只请求立体声（2 声道）；`channels > max_channels` 会在加载前被拒绝。 |
| `destroy(handle)` | 释放实例。宿主在卸载动态库**之前**调用（`DspHost::drop` 先 `destroy` 再释放 `Library`）。 |
| `process(handle, buf, frames, channels)` | 原地处理 `frames * channels` 个交错 `f32`（L R L R ...）。返回 `0` 成功；任何非 `0` 返回都会让宿主把该实例标记为失败并自动回退内置链。**不得分配内存、加锁、阻塞或让 panic 跨 FFI 逃逸**。 |
| `set_parameter(handle, key, value)` | 按 UTF-8 NUL 结尾 key 写入 `f32` 参数，成功返回 `0`。未知 key 建议返回非 `0`（宿主映射为 `ParameterFailed`）。 |
| `get_parameter(handle, key, out)` | 读取参数写入 `*out`，成功返回 `0`。 |
| `latency_frames(handle)` | 可选（可为 `NULL`）；报告处理的额外延迟帧数，供宿主补偿/显示。 |
| `reset(handle)` | 清空延迟线/卷积历史（seek、切歌、设备切换时宿主调用）。 |

## 3. 线程与安全边界

- 一个实例只允许单线程独占使用；宿主类型 `DspHost` 为 `Send` 但非 `Sync`，创建在界面/构建线程，
  随后移交给音频 feeder 线程，不会并发调用同一 handle。
- 外部库在**进程内**运行：插件崩溃/死循环无法被宿主捕获，只能加载可信库。
- 宿主在以下情况自动禁用当前实例并回退内置链（同时 toast + `tracing` 日志，并发送带匹配
  `request_id` 的 `ExternalDspFailed`）：
  - 加载失败、符号缺失、ABI/结构大小不匹配、元数据非法、`flags` 缺少
    `FLAG_REPLACES_MAIN_CHAIN`、`create` 返回 `NULL`；
  - `process` 返回非 `0`：当前块与后续块立即回退内置链并保持 bit-exact，后续调用返回 `Disabled`
    直到重新加载（或采样率变化时按新采样率重载库）；
  - 采样率变化重载失败（库缺失/加载失败）；
  - 参数调用失败仅返回错误，不会破坏音频输出。
- 推荐把外部引擎的增益控制在合理范围（宿主仍以限幅/真峰值/dither 尾链保护输出）；
  插件应自行处理 `f32` 非有限值（宿主不会替其清洗）。

## 4. 最小示例（C）

```c
#include "moremusic_dsp.h"
#include <stdlib.h>

typedef struct { float gain; } GainEq;

static void *eq_create(uint32_t rate, uint32_t ch) {
    (void)rate; (void)ch;
    GainEq *g = (GainEq *)calloc(1, sizeof(GainEq));
    if (g) g->gain = 1.0f;
    return g;
}
static void eq_destroy(void *h) { free(h); }
static int32_t eq_process(void *h, float *buf, uint32_t frames, uint32_t ch) {
    GainEq *g = (GainEq *)h;
    for (uint32_t i = 0; i < frames * ch; ++i) buf[i] *= g->gain;
    return 0;
}
static int32_t eq_set(void *h, const char *key, float v) {
    GainEq *g = (GainEq *)h;
    if (strcmp(key, "gain") == 0) { g->gain = v; return 0; }
    return -2;
}
static int32_t eq_get(void *h, const char *key, float *out) {
    GainEq *g = (GainEq *)h;
    if (strcmp(key, "gain") == 0) { *out = g->gain; return 0; }
    return -2;
}
static uint32_t eq_latency(void *h) { (void)h; return 0; }
static void eq_reset(void *h) { (void)h; }

static const MmDspPluginInfo EQ_INFO = { "gain-eq", "1.0.0", "MoreMusic", 2, 1u };
static const MmDspPluginApi EQ_API = {
    MM_DSP_ABI_VERSION, sizeof(MmDspPluginApi), &EQ_INFO,
    eq_create, eq_destroy, eq_process, eq_set, eq_get, eq_latency, eq_reset
};

MM_DSP_EXPORT const MmDspPluginApi *moremusic_dsp_entry_v1(void) { return &EQ_API; }
```

## 5. 版本与兼容规则

- `abi_version` 必须等于 `1`；未来破坏性变更会提升版本并新增入口符号（如 `moremusic_dsp_entry_v2`），
  宿主按 `v1` 入口只加载 v1 插件。
- `struct_size` 必须严格等于宿主编译时的 `sizeof(MmDspPluginApi)`；新增字段属于破坏性变更（提升版本）。
- 参数 key 是开放集合（如 `gain`、`bypass` 等由插件定义）；宿主提供 `set_parameter`/`get_parameter`
  原语，插件应返回明确错误码拒绝未知 key。
- 插件声明 `flags & 1`（`MM_DSP_FLAG_REPLACES_MAIN_CHAIN`）表示可替代内置主链；宿主
  `DspAdapter` **要求**该位必须置位，未设置时拒绝加载并回退内置主链（`inspect_provider` 仍可用于
  诊断）。`tests/fixture_flags0` 是专门的 `flags = 0` 回归 fixture。
- 采样率变化（设备重开/设置修改）会以新采样率重新 `create` 实例：宿主重新加载动态库并重采样缓存
  IR；若插件加载失败，禁用外部 DSP 并通知 `ExternalDspFailed`，空间音效按缓存 IR 继续或按缺失
  情况通知 `SpatialFailed`。

## 6. 测试用插件

`crates/mm-dsp-host/tests/fixture_plugin` 是一个独立的 `cdylib`（与主 workspace 隔离），
导出 `moremusic_dsp_entry_v1`，提供 `gain`（默认 1.0）与 `fail_next` 参数、64 帧延迟报告，
用于 CI 覆盖加载、参数读写、处理、失败禁用与卸载重载；`tests/fixture_bad` 返回 `abi_version=99`
用于验证 ABI 不匹配拒绝；`tests/fixture_flags0` 声明 `flags = 0` 用于验证主链替换标志拒绝。
集成测试 `crates/mm-dsp-host/tests/loader_it.rs` 通过 `cargo build --offline`
构建测试动态库后加载；`mm-app` 的 `DspAdapter` 测试覆盖 flags0 拒绝、旧宿主卸载、process 失败
回退、采样率重载/重采样与 feeder 不读盘。
