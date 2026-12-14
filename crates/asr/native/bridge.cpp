// Тонкая граница с whisper.cpp b5907. Один контекст на процесс.
// Настройки ggml и структуры whisper никогда не пересекают границу ABI.
#include "whisper.h"
#include "ggml-backend.h"
#include <atomic>
#include <cstdio>
#include <cstring>
#include <memory>
#include <new>

#define API extern "C" __declspec(dllexport)
namespace {
    std::atomic<bool> gpu_used{false}, gpu_failed{false}, oom{false};
    using Notify = bool (*)(void *, int);
    struct Callback {
        Notify notify;
        void *data;
    };

    void log_line(ggml_log_level, const char *text, void *) {
        // Из библиотеки не выводим ни диагностику с путями, ни распознанные слова.
        if (std::strstr(text, "whisper_backend_init_gpu: using ")) gpu_used = true;
        if (std::strstr(text, "whisper_backend_init_gpu: failed") ||
            std::strstr(text, "whisper_backend_init_gpu: no GPU")) gpu_failed = true;
        if (std::strstr(text, "out of memory") || std::strstr(text, "failed to allocate")) oom = true;
    }

    bool aborted(void *p) {
        const auto &cb = *static_cast<Callback *>(p);
        return cb.notify(cb.data, -1);
    }

    void progress(whisper_context *, whisper_state *, int percent, void *p) {
        const auto &cb = *static_cast<Callback *>(p);
        cb.notify(cb.data, percent);
    }
}

// 0 — успех, 1 — устройство, 2 — модель, 3 — память, 4 — прочая ошибка.
API int kt_open(void *model, size_t bytes, const char *dir, const char *backend, int index,
                char *name, size_t cap, whisper_context **result) try {
    whisper_log_set(log_line, nullptr);
    ggml_log_set(log_line, nullptr);
    ggml_backend_load_all_from_path(dir);
    auto params = whisper_context_default_params();
    params.use_gpu = std::strcmp(backend, "CPU") != 0;
    int gpu_index = 0;
    const char *device = nullptr;
    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        auto dev = ggml_backend_dev_get(i);
        auto type = ggml_backend_dev_type(dev);
        bool gpu = type == GGML_BACKEND_DEVICE_TYPE_GPU || type == GGML_BACKEND_DEVICE_TYPE_IGPU;
        bool match = params.use_gpu
            ? gpu && !std::strncmp(ggml_backend_dev_name(dev), backend, std::strlen(backend))
            : type == GGML_BACKEND_DEVICE_TYPE_CPU;
        if (match && index-- == 0) {
            params.gpu_device = gpu_index;
            device = ggml_backend_dev_description(dev);
            if (gpu) {
                size_t available = 0, total = 0;
                ggml_backend_dev_memory(dev, &available, &total);
                if (total && available < bytes) return 3;
            }
            break;
        }
        if (gpu) ++gpu_index;
    }
    if (!device || !*device || std::strlen(device) >= cap) return 1;
    std::snprintf(name, cap, "%s", device);
    std::unique_ptr<whisper_context, decltype(&whisper_free)> ctx(
        whisper_init_from_buffer_with_params(model, bytes, params), whisper_free);
    if (oom) return 3;
    if (params.use_gpu && (!gpu_used || gpu_failed)) return 1;
    if (!ctx) return 2;
    *result = ctx.release();
    return 0;
} catch (const std::bad_alloc &) { return 3; }
  catch (...) { return 4; }

API int kt_run(whisper_context *ctx, const float *audio, int count, const char *lang,
               int threads, Notify notify, void *data, int *segments, const char **language) try {
    auto p = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    p.print_progress = p.print_realtime = p.print_timestamps = p.print_special = false;
    p.no_context = true;
    p.language = lang;
    p.n_threads = threads;
    Callback cb{notify, data};
    p.abort_callback = aborted;
    p.progress_callback = progress;
    p.abort_callback_user_data = p.progress_callback_user_data = &cb;
    oom = false;
    int rc = whisper_full(ctx, p, audio, count);
    if (oom) return 3;
    if (rc != 0) return 4;
    *segments = whisper_full_n_segments(ctx);
    *language = whisper_lang_str(whisper_full_lang_id(ctx));
    return 0;
} catch (const std::bad_alloc &) { return 3; }
  catch (...) { return 4; }

API const char *kt_segment(whisper_context *ctx, int index, int64_t *start, int64_t *end) {
    *start = whisper_full_get_segment_t0(ctx, index);
    *end = whisper_full_get_segment_t1(ctx, index);
    return whisper_full_get_segment_text(ctx, index);
}

API void kt_free(whisper_context *ctx) { whisper_free(ctx); }
