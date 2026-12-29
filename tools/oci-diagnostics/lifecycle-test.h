#ifndef ALTORA_LIFECYCLE_H
#define ALTORA_LIFECYCLE_H
#include "session-test.h"

#define PROFILE "AltoraDB Release 19.0.0.0.0 - OCI compatibility test"
typedef int (__cdecl *Version)(void *,void *,unsigned char *,uint32_t,uint8_t);
typedef int (__cdecl *Release)(void *,void *,unsigned char *,uint32_t,uint8_t,uint32_t *);
typedef struct { Version version; Release release; } VersionApi;
static int bind_versions(HMODULE dll,VersionApi *v) {
    FARPROC a=GetProcAddress(dll,"OCIServerVersion"),b=GetProcAddress(dll,"OCIServerRelease");
    EXPECT(a && b);
    memcpy(&v->version,&a,sizeof(a));
    memcpy(&v->release,&b,sizeof(b));
    return 0;
}

// Same handles across two logins. The IDE binds the user before begin,
// while other clients set the service context's session after begin.
typedef int (__cdecl *EndSession)(void *,void *,void *,uint32_t);
static int lifecycle_test(HMODULE dll) {
    Api a;
    SessionApi s;
    VersionApi v;
    EXPECT(bind_versions(dll,&v)==0);
    EndSession end;
    FARPROC fn=GetProcAddress(dll,"OCISessionEnd");
    EXPECT(fn && bind_api(dll,&a)==0 && bind_session(dll,&s)==0);
    memcpy(&end,&fn,sizeof(fn));
    LoginHandles h={0};
    EXPECT(prepare_login(a,&h)==0);
    for (unsigned pass=0;pass<2;pass++) {
        EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES,0)==0);
        EXPECT(s.set(h.svc,3,h.server,0,6,h.error)==0);
        if (!pass) EXPECT(s.set(h.svc,3,h.session,0,7,h.error)==0);
        char user[]="QA_USER_SENTINEL", password[]="QA_PASS_SENTINEL";
        EXPECT(s.set(h.session,9,user,sizeof(user)-1,22,h.error)==0);
        EXPECT(s.set(h.session,9,password,sizeof(password)-1,23,h.error)==0);
        EXPECT(s.begin(h.svc,h.error,h.session,1,0)==0);
        if (pass) EXPECT(s.set(h.svc,3,h.session,0,7,h.error)==0);
        unsigned char buf[sizeof(PROFILE)];
        uint32_t number=0;
        EXPECT(v.version(h.svc,h.error,buf,sizeof(buf),3)==0);
        EXPECT(!memcmp(buf,PROFILE,sizeof(buf)));
        memset(buf,0x55,sizeof(buf));
        EXPECT(v.release(h.server,h.second,buf,sizeof(buf),8,&number)==0);
        EXPECT(number==0x13000000 && !memcmp(buf,PROFILE,sizeof(buf)));
        void *bound=NULL;
        EXPECT(s.read(h.svc,3,&bound,NULL,7,h.error)==0 && bound==h.session);
        EXPECT(end(h.svc,h.error,h.session,0)==0);
        EXPECT(s.read(h.svc,3,&bound,NULL,7,h.error)==-1);
        EXPECT(s.detach(h.server,h.error,0)==0);
    }
    EXPECT(release_login(a,h)==0);
    return 0;
}
#endif
