#include <windows.h>
#include "lifecycle-test.h"

static int edge_cases(HMODULE dll) {
    Api a;
    SessionApi s;
    EndSession end;
    FARPROC fn=GetProcAddress(dll,"OCISessionEnd");
    EXPECT(fn && bind_api(dll,&a)==0 && bind_session(dll,&s)==0);
    memcpy(&end,&fn,sizeof(fn));
    // Flags are strict and read at environment creation only.
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_SESSION","1"));
    EXPECT(regression_test(dll)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_ATTACH","1"));
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_SESSION","10"));
    EXPECT(session_test(dll)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_SESSION","1"));
    LoginHandles h={0},foreign={0};
    EXPECT(prepare_login(a,&h)==0 && prepare_login(a,&foreign)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_SESSION",NULL));
    void *svc2=NULL,*usr2=NULL,*srv2=NULL;
    EXPECT(a.alloc(h.env,&svc2,3,0,NULL)==0);
    EXPECT(a.alloc(h.env,&usr2,9,0,NULL)==0);
    EXPECT(a.alloc(h.env,&srv2,8,0,NULL)==0);
    EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES-1,0)==-1);
    EXPECT(s.begin(h.svc,h.error,h.session,1,0)==-1);
    EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES,0)==0);
    EXPECT(a.attach(srv2,h.error,local_target,TARGET_BYTES,0)==0);
    EXPECT(s.set(h.svc,3,h.server,0,6,h.error)==0);
    EXPECT(s.set(svc2,3,srv2,0,6,h.error)==0);
    EXPECT(s.begin(h.svc,h.error,foreign.session,1,0)==-2);
    EXPECT(s.begin(h.svc,foreign.error,h.session,1,0)==-2);
    EXPECT(s.begin(h.svc,h.error,h.session,1,2)==-1);
    EXPECT(s.begin(h.svc,h.error,h.session,2,0)==-1);
    EXPECT(end(h.svc,h.error,h.session,0)==-1);
    EXPECT(s.begin(h.svc,h.error,h.session,1,0)==0);
    EXPECT(s.begin(h.svc,h.error,h.session,1,0)==-1);
    EXPECT(s.begin(h.svc,h.error,usr2,1,0)==-1);
    EXPECT(s.begin(svc2,h.error,h.session,1,0)==-1);
    EXPECT(s.set(svc2,3,h.session,0,7,h.error)==-1);
    EXPECT(s.set(h.svc,3,usr2,0,7,h.error)==-1);
    EXPECT(s.set(h.svc,3,srv2,0,6,h.error)==-1);
    EXPECT(end(h.svc,h.error,h.session,2)==-1);
    EXPECT(end(h.svc,h.error,foreign.session,0)==-2);
    EXPECT(end(h.svc,foreign.error,h.session,0)==-2);
    EXPECT(end(h.svc,h.error,usr2,0)==-1);
    EXPECT(end(svc2,h.error,h.session,0)==-1);
    EXPECT(end(h.svc,h.error,h.session,0)==0);
    EXPECT(end(h.svc,h.error,h.session,0)==-1);
    EXPECT(s.begin(h.svc,h.error,h.session,1,0)==0);
    EXPECT(s.detach(h.server,h.error,0)==0);
    EXPECT(end(h.svc,h.error,h.session,0)==-1);
    EXPECT(s.begin(svc2,h.error,h.session,1,0)==0);
    EXPECT(a.drop(svc2,3)==0);
    EXPECT(s.set(h.svc,3,srv2,0,6,h.error)==0);
    EXPECT(s.begin(h.svc,h.error,h.session,1,0)==0);
    EXPECT(a.drop(h.session,9)==0);
    EXPECT(s.begin(h.svc,h.error,usr2,1,0)==0);
    EXPECT(a.drop(srv2,8)==0);
    EXPECT(end(h.svc,h.error,usr2,0)==-1);
    EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES,0)==0);
    EXPECT(s.set(h.svc,3,h.server,0,6,h.error)==0);
    EXPECT(s.begin(h.svc,h.error,usr2,1,0)==0);
    EXPECT(a.drop(h.env,1)==0);
    EXPECT(end(h.svc,h.error,usr2,0)==-2);
    EXPECT(release_login(a,foreign)==0);
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    if (argc!=2) return 2;
    HMODULE dll=LoadLibraryW(argv[1]);
    EXPECT(dll);
    EXPECT(edge_cases(dll)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_SESSION","1"));
    EXPECT(lifecycle_test(dll)==0);
    EXPECT(FreeLibrary(dll));
    puts("PASS lifecycle flags, ownership, invalid calls, forced cleanup, reuse");
    return 0;
}
