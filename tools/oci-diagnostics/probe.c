// AltoraDB x86 diagnostic. Optional loopback SELECT transport in runtime.c.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <stdint.h>
#include <stdio.h>
#include <stdarg.h>
#include <string.h>
#ifndef __i386__
#error Win32 cdecl only
#endif

static WCHAR logfile[1024];

static void append(const char *row) {
    if (!logfile[0]) return;
    HANDLE f=CreateFileW(logfile,FILE_APPEND_DATA,FILE_SHARE_READ|FILE_SHARE_WRITE,
                         NULL,OPEN_ALWAYS,FILE_ATTRIBUTE_NORMAL,NULL);
    if (f==INVALID_HANDLE_VALUE) return;
    DWORD written;
    WriteFile(f,row,(DWORD)lstrlenA(row),&written,NULL);
    CloseHandle(f);
}

// Only constant identifiers, status codes, modes, types and lengths. Do not
// log addresses, SQL, connection strings or any caller-supplied strings.
void trace_call(const char *format, ...) {
    DWORD error=GetLastError();
    char line[320];
    va_list args;
    va_start(args,format);
    int n=vsnprintf(line,sizeof(line)-1,format,args);
    va_end(args);
    if (n>0 && (size_t)n<sizeof(line)-1) {
        line[n]='\n';
        line[n+1]=0;
        append(line);
    }
    SetLastError(error);
}

static void log_path(void) {
    WCHAR buf[1024];
    DWORD n=GetEnvironmentVariableW(L"ALTORA_OCI_PROBE_DIR",buf,ARRAYSIZE(buf));
    if(n<3 || n>980 || buf[1]!=':' || buf[2]!='\\') return;
    const WCHAR *prefix=L"\\p0-";
    while(*prefix) buf[n++]=*prefix++;
    DWORD id=GetCurrentProcessId(); WCHAR digits[10]; int count=0;
    do { digits[count++]=L'0'+id%10; id/=10; } while(id);
    while(count) buf[n++]=digits[--count];
    const WCHAR *suffix=L".log";
    while(*suffix) buf[n++]=*suffix++;
    for(DWORD i=0;i<n;i++) logfile[i]=buf[i];
}

void discard_handles(void);
BOOL WINAPI DllMain(HINSTANCE mod,DWORD reason,LPVOID reserved) {
    DWORD error=GetLastError();
    (void)mod;
    if(reason==DLL_PROCESS_ATTACH) {
        log_path();
        append("ATTACH main\n");
    } else if(reason==DLL_PROCESS_DETACH && !reserved) {
        discard_handles();
        append("DETACH main\n");
    }
    SetLastError(error);
    return TRUE;
}

void __cdecl OCIClientVersion(int32_t *a,int32_t *b,int32_t *c,int32_t *d,int32_t *e) {
    trace_call("CALL_VERSION OCIClientVersion");
    int32_t *out[]={a,b,c,d,e};
    for(int i=0;i<5;i++) if(out[i]) *out[i]=(i==1 ? 13 : i==2 ? 1 : 0);
}

// Only x86 caller-cleanup stubs. No incoming arguments are inspected.
#define STUB_STATUS(fn) int __cdecl fn(void) {trace_call("CALL_ERROR " #fn); return -1;}
#define STUB_PTR(fn) void *__cdecl fn(void) {trace_call("CALL_NULL " #fn); return NULL;}
#define STUB_ZERO(fn) uint32_t __cdecl fn(void) {trace_call("CALL_ZERO " #fn); return 0;}
#define STUB_REF(fn) int __cdecl fn(void) {trace_call("CALL_NULL_REF " #fn); return 1;}
#define STUB_VOID(fn) void __cdecl fn(void) {trace_call("CALL_VOID " #fn);}
#define STUB_STOP(fn) void __cdecl fn(void) {trace_call("CALL_STOP " #fn); ExitProcess(74);}
#include "stubs.inc"
