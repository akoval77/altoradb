#ifndef ALTORA_SQL_TEST_H
#define ALTORA_SQL_TEST_H
#include "session-test.h"

typedef uint32_t U;
typedef int32_t I;
typedef uint16_t H;
typedef void *P;
typedef struct {
    int (__cdecl *prepare)(P,P,const unsigned char *,U,U,U);
    int (__cdecl *byname)(P,P*,P,const unsigned char *,I,P,I,H,P,H*,H*,U,U*,U);
    int (__cdecl *bypos)(P,P*,P,U,P,I,H,P,H*,H*,U,U*,U);
    int (__cdecl *execute)(P,P,P,U,U,const void *,P,U);
    int (__cdecl *param)(const void *,U,P,P*,U);
    int (__cdecl *alloc_desc)(const void *,P*,U,size_t,P*);
    int (__cdecl *free_desc)(P,U);
    int (__cdecl *define)(P,P*,P,U,P,I,H,P,H*,H*,U);
    int (__cdecl *fetch2)(P,P,U,H,I,U);
    int (__cdecl *fetch)(P,P,U,H,U);
    int (__cdecl *end)(P,P,P,U);
} Sql;

static int bind_sql(HMODULE dll,Sql *q) {
#define LOAD(field,name) do {FARPROC f=GetProcAddress(dll,#name); EXPECT(f); memcpy(&q->field,&f,sizeof(f));} while(0)
    LOAD(prepare,OCIStmtPrepare);
    LOAD(byname,OCIBindByName);
    LOAD(bypos,OCIBindByPos);
    LOAD(execute,OCIStmtExecute);
    LOAD(param,OCIParamGet);
    LOAD(alloc_desc,OCIDescriptorAlloc);
    LOAD(free_desc,OCIDescriptorFree);
    LOAD(define,OCIDefineByPos);
    LOAD(fetch2,OCIStmtFetch2);
    LOAD(fetch,OCIStmtFetch);
    LOAD(end,OCISessionEnd);
#undef LOAD
    return 0;
}

#endif
