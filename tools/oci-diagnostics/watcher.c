// Win32 diagnostic for the Altora P0 smoke test and PL/SQL Developer 15.
// Observe only a new P0 child. No process attach or code patches.
#define _WIN32_WINNT 0x0A00
#define PSAPI_VERSION 2
#include <windows.h>
#include <psapi.h>
#include <stdio.h>
#include <wchar.h>

static const wchar_t *names[] = { L"altora_oci_probe.dll", L"oci.dll" };
static LPVOID bases[2];
static ULONGLONG started, mapped[2];
static unsigned loads[2], unloads[2], total, unknown;
static wchar_t path[32768];

#include "lookups.h"

static int error(const char *step) {
    fprintf(stderr, "FAIL %s (Win32 %lu)\n", step, GetLastError());
    return 1;
}

static void on_load(HANDLE process, const LOAD_DLL_DEBUG_INFO *info) {
    ULONGLONG now = GetTickCount64();
    DWORD n = 0;
    ++total;
    if (info->hFile) {
        n = GetFinalPathNameByHandleW(info->hFile, path, ARRAYSIZE(path), FILE_NAME_NORMALIZED);
        CloseHandle(info->hFile);
    }
    if (!n || n >= ARRAYSIZE(path)) {
        n = GetMappedFileNameW(process, info->lpBaseOfDll, path, ARRAYSIZE(path));
    }
    if (!n || n >= ARRAYSIZE(path)) { ++unknown; return; }
    path[n] = 0;
    const wchar_t *slash = wcsrchr(path, L'\\');
    const wchar_t *leaf = slash ? slash + 1 : path;
    notice_api(leaf, info->lpBaseOfDll);
    for (int i = 0; i < 2; ++i) {
        if (_wcsicmp(leaf, names[i])) continue;
        bases[i] = info->lpBaseOfDll;
        mapped[i] = now;
        ++loads[i];
        observe_all(1);
        printf("LOAD %ls t=%llu ms\n", names[i], now - started);
    }
}

static void on_unload(LPVOID base) {
    for (int i = 0; i < 2; ++i) {
        if (base && bases[i] == base) {
            ++unloads[i];
            bases[i] = NULL;
            if (!bases[0] && !bases[1]) observe_all(0);
            ULONGLONG now = GetTickCount64();
            printf("UNLOAD %ls t=%llu ms span=%llu ms\n", names[i], now - started, now - mapped[i]);
        }
    }
}

static int valid_tag(const wchar_t *tag) {
    if (wcslen(tag) != 20 || wcsncmp(tag, L"AltoraP0", 8)) return 0;
    for (int i = 8; i < 20; ++i)
        if (!wcschr(L"0123456789abcdefABCDEF", tag[i])) return 0;
    return 1;
}

int wmain(int argc, wchar_t **argv) {
    setvbuf(stdout, NULL, _IONBF, 0);
    if (!setup_api()) return error("GetProcAddress owner");
    if (argc != 3) return 2;
    const int smoke = !wcscmp(argv[1], L"control");
    if (!smoke && !valid_tag(argv[1])) return 2;
    const wchar_t *exe = argv[2];
    const wchar_t *leaf = wcsrchr(exe, L'\\');
    if (wcslen(exe) < 4 || exe[1] != L':' || exe[2] != L'\\' || !leaf ||
        _wcsicmp(leaf + 1, smoke ? L"lookup-check.exe" : L"plsqldev.exe") ||
        wcschr(exe, L'"')) return 2;

    static wchar_t command[32768], tmp[32768];
    DWORD len = GetEnvironmentVariableW(L"TEMP", tmp, ARRAYSIZE(tmp));
    if (!len || len >= ARRAYSIZE(tmp) || wcschr(tmp,L'"')) return 2;
    int size = smoke ? swprintf(command, ARRAYSIZE(command), L"\"%ls\"", exe) :
        swprintf(command, ARRAYSIZE(command),
            L"\"%ls\" NoConnectionList NoLoadDesktop NoPlugins Registry=%ls PREFPATH=\"%ls\\%ls\\Preferences\"",
            exe, argv[1], tmp, argv[1]);
    if (size < 0 || size >= 32767) return 2;

    STARTUPINFOW startup = {0};
    PROCESS_INFORMATION child = {0};
    startup.cb = sizeof(startup);
    started = GetTickCount64();
    if (!CreateProcessW(exe, command, NULL, NULL, FALSE, DEBUG_ONLY_THIS_PROCESS,
                        NULL, NULL, &startup, &child)) return error("CreateProcess");
    CloseHandle(child.hThread);
    if (!DebugSetProcessKillOnExit(FALSE)) return error("DebugSetProcessKillOnExit");
    printf("%s PID: %lu\n", smoke ? "Control" : "IDE", child.dwProcessId);
    int initial = 1;
    DWORD exit_code = 1;
    for (;;) {
        DEBUG_EVENT event;
        if (!WaitForDebugEvent(&event, INFINITE)) return error("WaitForDebugEvent");
        DWORD response = DBG_CONTINUE;
        switch (event.dwDebugEventCode) {
        case CREATE_THREAD_DEBUG_EVENT:
            add_thread(event.dwThreadId, event.u.CreateThread.hThread);
            break;
        case EXIT_THREAD_DEBUG_EVENT:
            drop_thread(event.dwThreadId);
            break;
        case CREATE_PROCESS_DEBUG_EVENT:
            image_base = event.u.CreateProcessInfo.lpBaseOfImage;
            add_thread(event.dwThreadId, event.u.CreateProcessInfo.hThread);
            if (event.u.CreateProcessInfo.hFile) CloseHandle(event.u.CreateProcessInfo.hFile);
            break;
        case LOAD_DLL_DEBUG_EVENT:
            on_load(child.hProcess, &event.u.LoadDll);
            break;
        case UNLOAD_DLL_DEBUG_EVENT:
            on_unload(event.u.UnloadDll.lpBaseOfDll);
            break;
        case EXCEPTION_DEBUG_EVENT:
            if (event.u.Exception.dwFirstChance &&
                event.u.Exception.ExceptionRecord.ExceptionCode == EXCEPTION_SINGLE_STEP &&
                lookup_event(child.hProcess,event.dwThreadId)) break;
            if (initial && event.u.Exception.dwFirstChance &&
                event.u.Exception.ExceptionRecord.ExceptionCode == EXCEPTION_BREAKPOINT)
                initial = 0;
            else response = DBG_EXCEPTION_NOT_HANDLED;
            break;
        case EXIT_PROCESS_DEBUG_EVENT:
            exit_code = event.u.ExitProcess.dwExitCode;
            break;
        }
        if (!ContinueDebugEvent(event.dwProcessId, event.dwThreadId, response))
            return error("ContinueDebugEvent");
        if (event.dwDebugEventCode == EXIT_PROCESS_DEBUG_EVENT) break;
    }
    CloseHandle(child.hProcess);
    printf("Process duration: %llu ms\n", GetTickCount64() - started);
    printf("Images: %u | unresolved: %u | exit: 0x%08lX\n", total, unknown, exit_code);
    printf("Altora loads=%u unloads=%u | Oracle loads=%u unloads=%u\n",
           loads[0], unloads[0], loads[1], unloads[1]);
    for (size_t i=0;i<ARRAYSIZE(threads);i++)
        if (threads[i].tid && threads[i].resume) ++incomplete;
    printf("TRACE requests=%u nulls=%u incomplete=%u\n",requests,failures,incomplete);
#ifdef ALTORA_BASELINE_STAGES
    // pending includes abandoned registrations, even after thread exit.
    printf("STAGES target=%u busy=%u invalid=%u symbol=%u registered=%u "
           "pending=%u completed=%u emitted=%u auxiliary=%u\n",
           stages.target, stages.busy, stages.invalid, stages.symbol, stages.registered,
           stages.registered - stages.completed, stages.completed, stages.emitted, stages.auxiliary);
#endif
    if (smoke && (exit_code || !loads[0] || !unloads[0] || !requests || incomplete)) return 3;
    return 0;
}
