#ifndef ALTORA_OCI_TEST_CONTRACT_H
#define ALTORA_OCI_TEST_CONTRACT_H

// Independent x86 caller view of the five entry points. No runtime includes.
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define EXPECT(x) do { if (!(x)) {fprintf(stderr,"Contract failed at %s:%d\n",__FILE__,__LINE__);return 40;} } while(0)
#define MESSAGE "ALT-00001: Welcome to AltoraDB. Server is not running."
typedef void *(__cdecl *NewMem)(void *,size_t);
typedef void *(__cdecl *ChangeMem)(void *,void *,size_t);
typedef void (__cdecl *DropMem)(void *,void *);
typedef struct {
    int (__cdecl *env)(void **,uint32_t,void *,NewMem,ChangeMem,DropMem,size_t,void **);
    int (__cdecl *alloc)(const void *,void **,uint32_t,size_t,void **);
    int (__cdecl *drop)(void *,uint32_t);
    int (__cdecl *attach)(void *,void *,const unsigned char *,int32_t,uint32_t);
    int (__cdecl *get)(void *,uint32_t,unsigned char *,int32_t *,unsigned char *,uint32_t,uint32_t);
} Api;

// Only the baseline fixture requests a journal. Record the actual return
// before checking it, including login's five repeated lookups.
typedef struct {
    FILE *stream;
    unsigned count;
} LookupJournal;

static inline FARPROC resolve_entry(HMODULE dll,const char *name,LookupJournal *journal) {
    FARPROC p=GetProcAddress(dll,name);
    if (journal)
        fprintf(journal->stream,"%u %s %s\n",++journal->count,p ? "FOUND" : "NULL",name);
    return p;
}

static inline int bind_api_logged(HMODULE dll,Api *api,LookupJournal *journal) {
#define BIND(field,key) do { FARPROC p=resolve_entry(dll,#key,journal); EXPECT(p); \
    memcpy(&api->field,&p,sizeof(p)); } while(0)
    BIND(env,OCIEnvCreate);
    BIND(alloc,OCIHandleAlloc);
    BIND(drop,OCIHandleFree);
    BIND(attach,OCIServerAttach);
    BIND(get,OCIErrorGet);
#undef BIND
    return 0;
}

static inline int bind_api(HMODULE dll,Api *api) {
    return bind_api_logged(dll,api,NULL);
}

// 0.4.0 recorded names, not argument values. Representative handle types:
// error, service context, server, session, transaction.
static inline int login_logged(HMODULE dll,LookupJournal *journal) {
    Api a;
    EXPECT(bind_api_logged(dll,&a,journal)==0);
    void *env[3], *h[3][5];
    uint32_t types[]={2,3,8,9,10};
    for (unsigned i=0;i<3;i++) {
        EXPECT(a.env(&env[i],1,NULL,NULL,NULL,NULL,0,NULL)==0 && env[i]);
        for(unsigned j=0;j<5;j++) {
            EXPECT(a.alloc(env[i],&h[i][j],types[j],0,NULL)==0 && h[i][j]);
            for(unsigned k=0;k<j;k++) EXPECT(h[i][j]!=h[i][k]);
        }
        const unsigned char target[]="PRIVATE_FIXTURE";
        EXPECT(a.attach(h[i][2],h[i][0],target,sizeof(target)-1,0)==-1);
        unsigned char text[128]={0};
        int32_t code=0;
        EXPECT(a.get(h[i][0],1,NULL,&code,text,sizeof(text),2)==0);
        EXPECT(code==1 && !memcmp(text,MESSAGE,sizeof(MESSAGE)));
        EXPECT(a.get(h[i][0],2,NULL,&code,text,sizeof(text),2)==100);
    }
    for (unsigned i=0;i<3;i++) {
        for(unsigned j=0;j<5;j++) EXPECT(a.drop(h[i][j],types[j])==0);
        EXPECT(a.drop(env[i],1)==0);
    }
    return 0;
}

static inline int login(HMODULE dll) {
    return login_logged(dll,NULL);
}

#endif
