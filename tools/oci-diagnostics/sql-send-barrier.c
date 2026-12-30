// Test-only replacement translation unit for altora_client.c. The temporary
// DLL is linked outside the package. Hold the return of the UPDATE payload
// send until OCIBreak has reached the condition wait and B has read a row.
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>

static HANDLE waiting,resume;
static BOOL fail_last;

__declspec(dllexport) void __cdecl arm_barrier(HANDLE entered,HANDLE release,BOOL fail) {
    waiting=entered;
    resume=release;
    fail_last=fail;
}

static int barrier_send(SOCKET socket,const char *buf,int n,int flags) {
    // The test UPDATE is the only E with two integer binds.
    enum { PAYLOAD=4+2*(1+8) };
    if (!resume || n!=PAYLOAD || buf[0]!=2) return send(socket,buf,n,flags);
    int sent=0;
    while (sent<n) {
        int part=send(socket,buf+sent,n-sent,flags);
        if (part<=0) return SOCKET_ERROR;
        sent+=part;
    }
    if (WaitForSingleObject(resume,5000)!=WAIT_OBJECT_0) ExitProcess(41);
    return fail_last ? SOCKET_ERROR : sent;
}

static BOOL barrier_wait(PCONDITION_VARIABLE cv,PSRWLOCK lock,DWORD timeout,ULONG flags) {
    if (!SetEvent(waiting)) ExitProcess(42);
    return SleepConditionVariableSRW(cv,lock,timeout,flags);
}

#define send barrier_send
#define SleepConditionVariableSRW barrier_wait
#include "altora_client.c"
