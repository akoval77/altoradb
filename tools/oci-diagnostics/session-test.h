#ifndef ALTORA_OCI_SESSION_TEST_H
#define ALTORA_OCI_SESSION_TEST_H

#include "contract.h"

#define SESSION_MESSAGE "ALT-00002: AltoraDB local attach succeeded. Sessions are not available."
#define LOCAL_TARGET "127.0.0.1:1/ALTORA_P0"
static const unsigned char local_target[]=LOCAL_TARGET;
enum { TARGET_BYTES=sizeof(local_target)-1 };

typedef struct {
    int (__cdecl *set)(void *,uint32_t,void *,uint32_t,uint32_t,void *);
    int (__cdecl *read)(const void *,uint32_t,void *,uint32_t *,uint32_t,void *);
    int (__cdecl *begin)(void *,void *,void *,uint32_t,uint32_t);
    int (__cdecl *detach)(void *,void *,uint32_t);
} SessionApi;

static int bind_session(HMODULE dll,SessionApi *api) {
#define BIND(field,key) do { FARPROC p=GetProcAddress(dll,#key); EXPECT(p); \
    memcpy(&api->field,&p,sizeof(p)); } while(0)
    BIND(set,OCIAttrSet);
    BIND(read,OCIAttrGet);
    BIND(begin,OCISessionBegin);
    BIND(detach,OCIServerDetach);
#undef BIND
    return 0;
}

// The two ERROR handles were indistinguishable in the Windows trace.
// Choose the first one consistently for the synthetic caller.
typedef struct {
    void *env,*svc,*server,*error,*second,*session;
} LoginHandles;

static int prepare_login(Api a,LoginHandles *h) {
    void *e=NULL;
    EXPECT(a.env(&e,3,NULL,NULL,NULL,NULL,0,NULL)==0 && e);
    h->env=e;
    EXPECT(a.alloc(e,&h->svc,3,0,NULL)==0 && h->svc);
    EXPECT(a.alloc(e,&h->server,8,0,NULL)==0 && h->server);
    EXPECT(a.alloc(e,&h->error,2,0,NULL)==0 && h->error);
    EXPECT(a.alloc(e,&h->second,2,0,NULL)==0 && h->second && h->second!=h->error);
    EXPECT(a.alloc(e,&h->session,9,0,NULL)==0 && h->session);
    return 0;
}

static int release_login(Api a,LoginHandles h) {
    EXPECT(a.drop(h.server,8)==0);
    EXPECT(a.drop(h.svc,3)==0);
    EXPECT(a.drop(h.error,2)==0);
    EXPECT(a.drop(h.second,2)==0);
    EXPECT(a.drop(h.session,9)==0);
    EXPECT(a.drop(h.env,1)==0);
    return 0;
}

// Exact 15-call docs/oci/traces/0.5.0.txt sequence, with local attach disabled.
static inline int regression_test(HMODULE dll) {
    Api a;
    LoginHandles h={0};
    EXPECT(bind_api(dll,&a)==0);
    EXPECT(prepare_login(a,&h)==0);
    EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES,0)==-1);
    int32_t code=0;
    unsigned char text[4001];
    memset(text,0x55,sizeof(text));
    EXPECT(a.get(h.error,1,NULL,&code,NULL,0,2)==-1 && code==1);
    code=0;
    EXPECT(a.get(h.error,1,NULL,&code,text,sizeof(text),2)==0);
    EXPECT(code==1 && !memcmp(text,MESSAGE,sizeof(MESSAGE)));
    return release_login(a,h);
}

// The caller opts in before creating the environment. Never use host credentials.
static inline int session_test(HMODULE dll) {
    Api a;
    SessionApi s;
    EXPECT(bind_api(dll,&a)==0 && bind_session(dll,&s)==0);
    for (unsigned i=0;i<2;i++) {
        LoginHandles h={0};
        EXPECT(prepare_login(a,&h)==0);
        EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES,0)==0);
        EXPECT(s.set(h.svc,3,h.server,0,6,h.error)==0);
        void *bound=NULL;
        EXPECT(s.read(h.svc,3,&bound,NULL,6,h.error)==0 && bound==h.server);
        char user[]="QA_USER_SENTINEL",password[]="QA_PASS_SENTINEL";
        EXPECT(s.set(h.session,9,user,sizeof(user)-1,22,h.error)==0);
        EXPECT(s.set(h.session,9,password,sizeof(password)-1,23,h.error)==0);
        EXPECT(s.begin(h.svc,h.error,h.session,1,0)==-1);
        int32_t code=0;
        unsigned char text[4001];
        memset(text,0x55,sizeof(text));
        EXPECT(a.get(h.error,1,NULL,&code,text,sizeof(text),2)==0);
        EXPECT(code==2 && !memcmp(text,SESSION_MESSAGE,sizeof(SESSION_MESSAGE)));
        EXPECT(s.detach(h.server,h.error,0)==0);
        EXPECT(release_login(a,h)==0);
    }
    return 0;
}

#endif
