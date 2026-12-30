// ALT-86. Synchronize with the scripted v6 peer through stdin, never by polling OCI.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static Api a;
static SessionApi s;
static Sql q;
static int (__cdecl *cancel)(P,P);
static LoginHandles h;
static P stmt;

static int begin(P svc,P user) {
    char name[]="altora";
    EXPECT(!s.set(svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(user,9,name,6,22,h.error));
    return s.begin(svc,h.error,user,1,0);
}

static int prepare(void) {
    static const unsigned char sql[]="select 7 as n from dual";
    return q.prepare(stmt,h.error,sql,sizeof(sql)-1,1,0);
}

static DWORD WINAPI execute(void *unused) {
    (void)unused;
    return q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0);
}

static DWORD WINAPI interrupt(void *context) {
    return cancel(context,h.second);
}

static int start_execute(HANDLE *thread) {
    *thread=CreateThread(NULL,0,execute,NULL,0,NULL);
    DWORD n;
    char ch;
    EXPECT(*thread && ReadFile(GetStdHandle(STD_INPUT_HANDLE),&ch,1,&n,NULL) && n==1 && ch=='!');
    return 0;
}

static int join(HANDLE thread,int expected) {
    DWORD rc;
    EXPECT(WaitForSingleObject(thread,9000)==WAIT_OBJECT_0);
    EXPECT(GetExitCodeThread(thread,&rc) && rc==(DWORD)expected && CloseHandle(thread));
    return 0;
}

static int failure(P err,const char *reason) {
    I code=0;
    unsigned char msg[128];
    char expected[128];
    snprintf(expected,sizeof(expected),"ALT-00007: Query failed. %s",reason);
    EXPECT(!a.get(err,1,NULL,&code,msg,sizeof(msg),2) && code==7);
    EXPECT(!strcmp((char *)msg,expected));
    return 0;
}

static int idle(P context) {
    EXPECT(cancel(context,h.second)==-1 && !failure(h.second,"NO_REQUEST"));
    return 0;
}

static int shared_server(void) {
    P svc=NULL,user=NULL,env=NULL,err=NULL;
    EXPECT(!a.alloc(h.env,&svc,3,0,NULL) && !a.alloc(h.env,&user,9,0,NULL));
    EXPECT(!begin(svc,user));
    EXPECT(!a.env(&env,3,NULL,NULL,NULL,NULL,0,NULL) && !a.alloc(env,&err,2,0,NULL));
    HANDLE thread;
    EXPECT(!start_execute(&thread));
    EXPECT(cancel(h.svc,h.error)==-2 && cancel(h.svc,err)==-2);
    EXPECT(cancel(stmt,h.second)==-2 && cancel(h.svc,NULL)==-2);
    EXPECT(cancel(h.server,h.second)==-1 && !idle(svc));
    EXPECT(!a.drop(env,1));
    EXPECT(q.end(h.svc,h.second,h.session,0)==-1 && a.drop(h.env,1)==-1);
    // An error or malformed echo on K must not damage E or clear its target.
    const char *errors[]={"NO_REQUEST","PROTOCOL","PROTOCOL","PROTOCOL","PROTOCOL","TRANSPORT"};
    for (U i=0;i<ARRAYSIZE(errors);i++) {
        EXPECT(cancel(h.svc,h.second)==-1 && !failure(h.second,errors[i]));
    }
    EXPECT(!cancel(h.svc,h.second));
    EXPECT(!join(thread,-1) && !failure(h.error,"CANCELLED"));
    EXPECT(!idle(h.svc) && !q.end(svc,h.error,user,0));
    return 0;
}

static int late_reply(void) {
    HANDLE thread;
    EXPECT(!start_execute(&thread));
    HANDLE delayed=CreateThread(NULL,0,interrupt,h.server,0,NULL);
    EXPECT(delayed && !join(thread,0)); // E succeeded while K is still pending.
    EXPECT(a.drop(h.second,2)==-1 && cancel(h.svc,h.second)==-2);
    EXPECT(q.end(h.svc,h.error,h.session,0)==-1 && s.detach(h.server,h.error,0)==-1);
    EXPECT(a.drop(h.svc,3)==-1 && a.drop(h.session,9)==-1 && a.drop(h.env,1)==-1);
    EXPECT(cancel(h.svc,h.error)==-1 && !failure(h.error,"NO_REQUEST"));
    EXPECT(!start_execute(&thread));
    EXPECT(!join(delayed,0)); // The old K reply must not erase the new E.
    EXPECT(!cancel(h.server,h.second));
    EXPECT(!join(thread,0) && !idle(h.server)); // Delivery does not imply CANCELLED.
    EXPECT(!q.end(h.svc,h.error,h.session,0));
    EXPECT(cancel(h.svc,h.second)==-1 && cancel(h.server,h.second)==-1);
    return 0;
}

static int relogin(void) {
    EXPECT(!begin(h.svc,h.session) && !idle(h.svc));
    EXPECT(!prepare() && !idle(h.svc));
    HANDLE thread;
    EXPECT(!start_execute(&thread));
    EXPECT(!cancel(h.svc,h.second));
    EXPECT(!join(thread,-1) && !failure(h.error,"CANCELLED"));
    EXPECT(!idle(h.svc) && !execute(NULL));
    // The peer stalls a fragmented reply. A bounded E timeout is a transport
    // failure, even if a K delivery was acknowledged.
    EXPECT(!start_execute(&thread));
    EXPECT(!cancel(h.svc,h.second));
    EXPECT(WaitForSingleObject(thread,35000)==WAIT_OBJECT_0);
    EXPECT(!join(thread,-1) && !failure(h.error,"TRANSPORT") && !idle(h.svc));
    EXPECT(execute(NULL)==(DWORD)-1 && !failure(h.error,"CLOSED"));
    EXPECT(!q.end(h.svc,h.error,h.session,0));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    FARPROC f=GetProcAddress(dll,"OCIBreak");
    EXPECT(f);
    memcpy(&cancel,&f,sizeof(f));
    EXPECT(!prepare_login(a,&h));
    EXPECT(!a.attach(h.server,h.error,local_target,TARGET_BYTES,0));
    EXPECT(!begin(h.svc,h.session) && !idle(h.svc));
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL) && !prepare() && !idle(h.server));
    EXPECT(!shared_server() && !late_reply() && !relogin());
    EXPECT(!a.drop(h.env,1) && FreeLibrary(dll));
    puts("PASS SQL addressed break x86");
    return 0;
}
