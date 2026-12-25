/*
 * MoreMusic DSP Provider ABI v1 (C header)
 *
 * A provider is a dynamic library (.dll/.so/.dylib) exporting exactly one
 * symbol, `moremusic_dsp_entry_v1`, which returns a pointer to a static
 * `MmDspPluginApi` table. The host validates `abi_version`, `struct_size`,
 * metadata and required function pointers before creating an instance.
 *
 * Threading: `create`/`destroy`/`process`/`reset`/parameter calls for one
 * handle must never run concurrently. The host owns a handle on one thread
 * at a time. `process` runs on the audio feeder thread: it MUST NOT allocate,
 * lock, block, or let panics/exceptions escape.
 */
#ifndef MOREMUSIC_DSP_H
#define MOREMUSIC_DSP_H

#include <stdint.h>

#ifdef _WIN32
#  define MM_DSP_EXPORT __declspec(dllexport)
#else
#  define MM_DSP_EXPORT __attribute__((visibility("default")))
#endif

#ifdef __cplusplus
extern "C" {
#endif

#define MM_DSP_ABI_VERSION 1u
#define MM_DSP_FLAG_REPLACES_MAIN_CHAIN 1u

typedef struct MmDspPluginInfo {
    const char *name;      /* UTF-8 NUL-terminated, non-empty */
    const char *version;   /* UTF-8 NUL-terminated, may be empty */
    const char *vendor;    /* UTF-8 NUL-terminated, may be empty */
    uint32_t max_channels; /* must be >= 2 */
    uint32_t flags;        /* bit 0: replaces the built-in main chain */
} MmDspPluginInfo;

typedef struct MmDspPluginApi {
    uint32_t abi_version;  /* must equal MM_DSP_ABI_VERSION */
    uint32_t struct_size;  /* must equal sizeof(MmDspPluginApi) */
    const MmDspPluginInfo *info;
    void *(*create)(uint32_t sample_rate, uint32_t channels);
    void (*destroy)(void *handle);
    int32_t (*process)(void *handle, float *interleaved, uint32_t frames, uint32_t channels);
    int32_t (*set_parameter)(void *handle, const char *key, float value);
    int32_t (*get_parameter)(void *handle, const char *key, float *out_value);
    uint32_t (*latency_frames)(void *handle); /* optional: may be NULL = 0 */
    void (*reset)(void *handle);
} MmDspPluginApi;

/* Return pointer to a static MmDspPluginApi; return values: 0 success, non-zero failure. */
MM_DSP_EXPORT const MmDspPluginApi *moremusic_dsp_entry_v1(void);

#ifdef __cplusplus
}
#endif

#endif /* MOREMUSIC_DSP_H */
