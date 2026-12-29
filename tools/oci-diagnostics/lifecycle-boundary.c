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

static int version_cases(HMODULE dll) {
    Api a;
    SessionApi s;
    VersionApi v;
    EXPECT(bind_api(dll,&a)==0 && bind_session(dll,&s)==0 && bind_versions(dll,&v)==0);
    for (unsigned wide=0;wide<=1;wide++) {
        LoginHandles h={0};
        void *other=NULL,*err=NULL;
        EXPECT(a.env(&other,0,NULL,NULL,NULL,NULL,0,NULL)==0);
        EXPECT(a.alloc(other,&err,2,0,NULL)==0);
        EXPECT(a.env(&h.env,wide ? 0x4000 : 0,NULL,NULL,NULL,NULL,0,NULL)==0);
        EXPECT(a.alloc(h.env,&h.error,2,0,NULL)==0);
        EXPECT(a.alloc(h.env,&h.server,8,0,NULL)==0);
        EXPECT(a.alloc(h.env,&h.svc,3,0,NULL)==0);
        EXPECT(a.alloc(h.env,&h.session,9,0,NULL)==0);
        const WCHAR target[]=L"127.0.0.1:1/ALTORA_P0", text[]=L"AltoraDB Release 19.0.0.0.0 - OCI compatibility test";
        const unsigned char *addr=wide ? (const unsigned char *)target : local_target;
        const unsigned char *want=wide ? (const unsigned char *)text : (const unsigned char *)PROFILE;
        unsigned char buf[sizeof(text)+3];
        uint32_t size=wide ? sizeof(text) : sizeof(PROFILE), number=0;
        EXPECT(a.attach(h.server,h.error,addr,(int32_t)(TARGET_BYTES*(wide+1)),0)==0);
        EXPECT(s.set(h.svc,3,h.server,0,6,h.error)==0);
        EXPECT(s.set(h.svc,3,h.session,0,7,h.error)==0);
        EXPECT(v.version(h.server,h.error,buf,size,8)==-1);
        EXPECT(v.version(h.svc,h.error,buf,size,3)==-1);
        EXPECT(s.begin(h.svc,h.error,h.session,1,0)==0);
        EXPECT(v.version(h.svc,err,buf,size,3)==-2);
        EXPECT(v.version(h.server,h.error,buf,size,3)==-2);
        EXPECT(v.version(h.env,h.error,buf,size,1)==-2);
        EXPECT(v.release(h.server,h.error,NULL,size,8,&number)==-1);
        EXPECT(v.release(h.server,h.error,buf,size,8,NULL)==-1);
        EXPECT(v.version(h.svc,h.error,buf,0,3)==-1 && !number);
        for (unsigned n=0;n<=size+1;n++) {
            memset(buf,0x55,sizeof(buf));
            number=0;
            unsigned step=wide+1;
            int rc=v.release(h.svc,h.error,buf,n,3,&number);
            EXPECT(rc==(n<step ? -1 : n<size ? 1 : 0));
            EXPECT(number==(n<step ? 0u : 0x13000000u));
            unsigned used=n<size ? n/step*step : size;
            if (used) {
                EXPECT(!memcmp(buf,want,used-step));
                for (unsigned i=used-step;i<used;i++) EXPECT(!buf[i]);
            }
            for (unsigned i=used;i<sizeof(buf);i++) EXPECT(buf[i]==0x55);
        }
        EXPECT(v.version(h.server,h.error,buf,size,8)==0 && !memcmp(buf,want,size));
        EXPECT(s.detach(h.server,h.error,0)==0);
        EXPECT(v.version(h.server,h.error,buf,size,8)==-1);
        EXPECT(v.version(h.svc,h.error,buf,size,3)==-1);
        EXPECT(a.drop(h.env,1)==0 && a.drop(other,1)==0);
        EXPECT(v.version(h.server,h.error,buf,size,8)==-2);
    }
    puts("PASS server version and release, narrow and UTF-16, capacities, invalid handles");
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    if (argc!=2) return 2;
    HMODULE dll=LoadLibraryW(argv[1]);
    EXPECT(dll);
    EXPECT(edge_cases(dll)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_SESSION","1"));
    EXPECT(lifecycle_test(dll)==0);
    EXPECT(version_cases(dll)==0);
    EXPECT(FreeLibrary(dll));
    puts("PASS lifecycle flags, ownership, invalid calls, forced cleanup, reuse");
    return 0;
}
