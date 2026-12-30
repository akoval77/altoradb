// Force a context switch inside the final Winsock send, after the peer can
// read E but before the sender knows whether the whole frame was sent.
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <stdio.h>
#include "altora_client.h"

#define CHECK(x) do { if (!(x)) {fprintf(stderr,"Break barrier failed at line %d\n",__LINE__);return 40;} } while (0)

static HANDLE entered,resume;
static SOCKET watched=INVALID_SOCKET;
static int written,fail_last;
enum { EXECUTE_BYTES=4+1+8+8+4 }; // length, E, request, plan, zero binds

static int barrier_send(SOCKET socket,const char *buf,int n,int flags) {
    if (socket!=watched || written>=EXECUTE_BYTES) return send(socket,buf,n,flags);
    if (fail_last && written+n==EXECUTE_BYTES) --n;
    int result=n ? send(socket,buf,n,flags) : SOCKET_ERROR;
    if (result>0) written+=result;
    if (!n || written==EXECUTE_BYTES) {
        if (!SetEvent(entered) || WaitForSingleObject(resume,5000)!=WAIT_OBJECT_0) ExitProcess(41);
    }
    return result;
}

// Release the sender only when the interrupt is about to wait for its
// outcome. The SRW lock makes this handoff independent of scheduling.
static BOOL barrier_wait(PCONDITION_VARIABLE cv,PSRWLOCK lock,DWORD timeout,ULONG flags) {
    if (!SetEvent(resume)) ExitProcess(42);
    return SleepConditionVariableSRW(cv,lock,timeout,flags);
}

#define send barrier_send
#define SleepConditionVariableSRW barrier_wait
#include "altora_client.c"
#undef SleepConditionVariableSRW
#undef send

static DWORD WINAPI execute(void *client) {
    return altora_execute(client,NULL,0);
}

static int run(void) {
    static const unsigned char sql[]="select 7 as n from dual";
    AltoraConnection *c;
    AltoraClient *client;
    AltoraMeta meta;
    CHECK(!altora_connect_v6(&c,altora_port()));
    CHECK(!altora_prepare_on(&client,c,sql,sizeof(sql)-1,&meta));
    watched=c->socket;
    written=0;
    HANDLE thread=CreateThread(NULL,0,execute,client,0,NULL);
    CHECK(thread && WaitForSingleObject(entered,5000)==WAIT_OBJECT_0);
    AltoraBreak copy;
    CHECK(!altora_break_snapshot(c,&copy) && copy.request==2);
    CHECK(altora_break_send(c,&copy)==(fail_last ? AR_NO_REQUEST : AR_OK));
    unsigned char cleared[sizeof(copy)]={0};
    CHECK(!memcmp(&copy,cleared,sizeof(copy)));
    DWORD result;
    CHECK(WaitForSingleObject(thread,5000)==WAIT_OBJECT_0 && GetExitCodeThread(thread,&result));
    CHECK(result==(fail_last ? AR_TRANSPORT : AR_CANCELLED) && CloseHandle(thread));
    CHECK(altora_break_snapshot(c,&copy)==AR_NO_REQUEST);
    watched=INVALID_SOCKET;
    CHECK(altora_close(client)==(fail_last ? AR_CLOSED : AR_OK));
    CHECK(altora_disconnect(c)==(fail_last ? AR_CLOSED : AR_OK));
    return 0;
}

int main(void) {
    entered=CreateEventW(NULL,FALSE,FALSE,NULL);
    resume=CreateEventW(NULL,FALSE,FALSE,NULL);
    CHECK(entered && resume && !run());
    fail_last=1;
    CHECK(!run());
    CHECK(CloseHandle(entered) && CloseHandle(resume));
    puts("PASS x86 E send barrier");
    return 0;
}
