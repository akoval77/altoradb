// Synthetic test-break.py DLL only. K can fail concurrently on another thread.
// No calls to stdio until after the failed E stream has been closed.
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <stdio.h>

typedef struct {
    ULONGLONG start, failed;
    const char *stage, *reason;
    int active;
} Measure;

static _Thread_local Measure sample;

static void measure_begin(ULONGLONG start) {
    sample=(Measure){.start=start,.active=1};
}

static void measure_failure(const char *reason) {
    if (sample.active && !sample.reason) {
        sample.failed=GetTickCount64()-sample.start;
        sample.reason=reason;
    }
}

static int measure_close(SOCKET s) {
    int result=closesocket(s);
    if (sample.active && sample.reason) {
        ULONGLONG elapsed=GetTickCount64()-sample.start;
        printf("Break client (ms) stage=%s reason=%s read=%llu close=%llu result=%s\n",
               sample.stage,sample.reason,sample.failed,elapsed,result ? "error" : "ok");
        fflush(stdout);
    }
    return result;
}

#define closesocket measure_close
#define TRACE_E(event) do { event; } while (0)
#include "altora_client.c"
