// Win32 x86 observer for the P0 child only. Hardware execution breakpoints
// observe the public GetProcAddress call and its return. No code patches,
// process attach, injection, OCI arguments or return addresses in reports.
#if !defined(__i386__)
#error Requires 32-bit Windows
#endif
#include <string.h>
#include <stdint.h>

typedef struct {
    DWORD tid;
    HANDLE handle; // borrowed from the OS until its exit event
    int active, from_exe;
    DWORD target, resume, after;
    char symbol[129];
} ObservedThread;
static ObservedThread threads[512];
static DWORD api_offset, api_entry;
static wchar_t owner[MAX_PATH];
static unsigned requests, failures, incomplete;
static int trace_on;
static LPVOID image_base;

// Aggregate counters for the separate synthetic baseline executable only.
// The watcher dispatches events serially. No new reads of the test child.
#ifdef ALTORA_BASELINE_STAGES
static struct {
    unsigned target, busy, invalid, symbol, registered, completed, emitted, auxiliary;
} stages;
#define COUNT_STAGE(field) (++stages.field)
#else
#define COUNT_STAGE(field) ((void)0)
#endif

static int setup_api(void) {
    FARPROC proc = GetProcAddress(GetModuleHandleW(L"kernel32.dll"), "GetProcAddress");
    HMODULE module;
    if (!proc || !GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS |
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, (LPCWSTR)(uintptr_t)proc, &module))
        return 0;
    DWORD n = GetModuleFileNameW(module, owner, ARRAYSIZE(owner));
    if (!n || n >= ARRAYSIZE(owner)) return 0;
    api_offset = (DWORD)(uintptr_t)proc - (DWORD)(uintptr_t)module;
    return 1;
}

static void notice_api(const wchar_t *leaf, LPVOID base) {
    const wchar_t *name = wcsrchr(owner, L'\\');
    if (name && !_wcsicmp(leaf, name + 1)) api_entry = (DWORD)(uintptr_t)base + api_offset;
}

static void observe_thread(ObservedThread *t, int enable) {
    if (enable == t->active) return;
    CONTEXT ctx = {0};
    ctx.ContextFlags = CONTEXT_DEBUG_REGISTERS;
    if (!GetThreadContext(t->handle, &ctx) ||
        (enable && (!api_entry || (ctx.Dr7 & 0x0f)))) { ++incomplete; return; }
    ctx.Dr7 &= ~0x00ff000fUL;
    if (enable) ctx.Dr7 |= 1;
    ctx.Dr0 = enable ? api_entry : 0;
    ctx.Dr1 = 0;
    if (!SetThreadContext(t->handle, &ctx)) { ++incomplete; return; }
    t->active = enable;
    if (!enable && t->resume) { ++incomplete; t->resume = 0; }
}

static void observe_all(int enable) {
    trace_on = enable;
    for (size_t i=0; i<ARRAYSIZE(threads); ++i)
        if (threads[i].tid) observe_thread(&threads[i], enable);
}

static void add_thread(DWORD tid, HANDLE h) {
    for (size_t i=0; i<ARRAYSIZE(threads); ++i) {
        if (threads[i].tid) continue;
        threads[i] = (ObservedThread){.tid=tid, .handle=h};
        if (trace_on) observe_thread(&threads[i], 1);
        return;
    }
    ++incomplete;
}

static ObservedThread *find_thread(DWORD tid) {
    for (size_t i=0; i<ARRAYSIZE(threads); ++i)
        if (threads[i].tid == tid) return &threads[i];
    return NULL;
}

static void drop_thread(DWORD tid) {
    ObservedThread *t = find_thread(tid);
    if (t) { if (t->resume) ++incomplete; t->tid = 0; }
}

static int export_name(HANDLE child, DWORD ptr, char name[129]) {
    if (ptr <= 65535) {
        snprintf(name,129,"#%lu",ptr);
        return 1;
    }
    // Read only the selected module's symbol, stopping at its first NUL.
    for (size_t i=0; i<129; ++i) {
        unsigned char ch;
        if (!ReadProcessMemory(child,(const void *)(uintptr_t)(ptr+i),&ch,1,NULL)) return 0;
        name[i]=(char)ch;
        if (!ch) return i != 0;
        if (!(('a'<=ch && ch<='z') || ('A'<=ch && ch<='Z') ||
              ('0'<=ch && ch<='9') || ch=='_' || ch=='@' || ch=='$' || ch=='?')) return 0;
    }
    return 0;
}

// Called only while the OS has suspended the test child for a debug event.
// Win32 stdcall arguments: return PC, HMODULE, LPCSTR/ordinal. EAX holds
// FARPROC or NULL on return. Match the stack as well as the thread and PC.
static int lookup_event(HANDLE child, DWORD tid) {
    ObservedThread *t = find_thread(tid);
    if (!t || !t->active) return 0;
    CONTEXT ctx={0};
    ctx.ContextFlags = CONTEXT_DEBUG_REGISTERS | CONTEXT_CONTROL | CONTEXT_INTEGER;
    if (!GetThreadContext(t->handle,&ctx)) { ++incomplete; return 0; }
    if (ctx.Eip == api_entry && (ctx.Dr6 & 1)) {
        DWORD args[3];
        if (!ReadProcessMemory(child,(void *)(uintptr_t)ctx.Esp,args,sizeof(args),NULL)) {
            ++incomplete;
        } else if (args[1] && (args[1]==(DWORD)(uintptr_t)bases[0] ||
                               args[1]==(DWORD)(uintptr_t)bases[1])) {
            COUNT_STAGE(target);
            if (t->resume || !args[0] || !export_name(child,args[2],t->symbol)) {
                if (t->resume) COUNT_STAGE(busy);
                else if (!args[0]) COUNT_STAGE(invalid);
                else COUNT_STAGE(symbol);
                ++incomplete;
            } else {
                COUNT_STAGE(registered);
                MEMORY_BASIC_INFORMATION region;
                t->from_exe = VirtualQueryEx(child,(const void *)(uintptr_t)args[0],
                                             &region,sizeof(region)) &&
                              region.AllocationBase == image_base;
                t->target = args[1]==(DWORD)(uintptr_t)bases[0] ? 0 : 1;
                t->resume = args[0];
                t->after = ctx.Esp + sizeof(args);
                ctx.Dr1 = t->resume;
                ctx.Dr7 |= 4;
            }
        }
    } else if (t->resume && ctx.Eip == t->resume && (ctx.Dr6 & 2)) {
        if (ctx.Esp != t->after) { ++incomplete; }
        else {
            COUNT_STAGE(completed);
            if (t->from_exe) {
                ++requests;
                if (!ctx.Eax) ++failures;
            }
            int written = printf("%s %s %s %s\n",t->from_exe ? "LOOKUP" : "AUX_LOOKUP",
                                 t->target ? "ORACLE" : "ALTORA",
                                 ctx.Eax ? "FOUND" : "NULL", t->symbol);
            if (!t->from_exe) COUNT_STAGE(auxiliary);
            else if (written >= 0) COUNT_STAGE(emitted);
        }
        t->resume=0;
        ctx.Dr1=0;
        ctx.Dr7 &= ~4UL;
    } else return 0;
    ctx.ContextFlags = CONTEXT_DEBUG_REGISTERS | CONTEXT_CONTROL;
    ctx.Dr6 &= ~3UL;
    ctx.EFlags |= 0x10000; // resume this instruction once
    if (!SetThreadContext(t->handle,&ctx)) { ++incomplete; return 0; }
    return 1;
}
