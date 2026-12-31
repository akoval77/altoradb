// ALT-129, ALT-130. Read the synthetic H8 LEDGER fixture through the exported x86 DLL.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static Api api;
static SessionApi s;
static Sql q;
static const unsigned char query[]="select * from ledger order by id";
enum { SQLT_CHR=1, SQLT_NUM=2, SQLT_VNU=6, SQLT_DAT=12 };
enum { ID, AMOUNT, D, COLS };
enum { BATCH=3 };

typedef struct {
    unsigned char data[BATCH*22];
    int16_t indicator[BATCH];
    H length[BATCH],rcode[BATCH];
} Output;

typedef struct {
    P svc,user,err,stmt,defs[COLS];
    Output out[COLS];
} Reader;

static int start(Reader *r,P env,P server,P err) {
    r->err=err;
    EXPECT(!api.alloc(env,&r->svc,3,0,NULL) && !api.alloc(env,&r->user,9,0,NULL));
    EXPECT(!api.alloc(env,&r->stmt,4,0,NULL));
    EXPECT(!s.set(r->svc,3,server,0,6,err));
    EXPECT(!s.set(r->user,9,(P)"altora",6,22,err));
    return s.begin(r->svc,err,r->user,1,0);
}

static int attr(P h,U type,P err,U key,U width,U expected) {
    U bytes=0;
    unsigned char actual[6],want[6];
    memset(actual,0xa5,sizeof(actual));
    memset(want,0xa5,sizeof(want));
    memcpy(want+1,&expected,width);
    EXPECT(!s.read(h,type,actual+1,&bytes,key,err));
    EXPECT(bytes==width && !memcmp(actual,want,sizeof(actual)));
    return 0;
}

static int metadata(Reader *r) {
    static const struct {
        const char *name;
        H type,size,precision,scale,nullable;
    } cols[COLS]={
        {"ID",SQLT_NUM,22,19,0,0},
        {"AMOUNT",SQLT_NUM,22,5,2,1},
        {"D",SQLT_DAT,7,0,0,1}
    };
    EXPECT(!attr(r->stmt,4,r->err,24,2,1)); // SELECT
    EXPECT(!attr(r->stmt,4,r->err,190,4,0)); // No binds
    EXPECT(!attr(r->stmt,4,r->err,18,4,COLS));
    for (U i=0;i<COLS;i++) {
        P param=NULL,name=NULL;
        U bytes=0;
        EXPECT(!q.param(r->stmt,4,r->err,&param,i+1) && param);
        EXPECT(!s.read(param,53,&name,&bytes,4,r->err));
        EXPECT(name && bytes==strlen(cols[i].name) && !memcmp(name,cols[i].name,bytes));
        EXPECT(!attr(param,53,r->err,1,2,cols[i].size));
        EXPECT(!attr(param,53,r->err,2,2,cols[i].type));
        EXPECT(!attr(param,53,r->err,5,2,cols[i].precision));
        EXPECT(!attr(param,53,r->err,6,1,cols[i].scale));
        EXPECT(!attr(param,53,r->err,7,1,cols[i].nullable));
        EXPECT(!attr(param,53,r->err,286,2,0));
        EXPECT(!attr(param,53,r->err,31,2,0));
        EXPECT(!attr(param,53,r->err,32,1,0));
        EXPECT(!q.free_desc(param,53));
    }
    return 0;
}

static int counts(Reader *r,U fetched,U total) {
    EXPECT(!attr(r->stmt,4,r->err,197,4,fetched));
    return attr(r->stmt,4,r->err,9,4,total);
}

static int execute(Reader *r) {
    EXPECT(!q.execute(r->svc,r->stmt,r->err,0,0,NULL,NULL,0));
    EXPECT(!counts(r,0,0));
    return metadata(r);
}

static int define(Reader *r,U col,H type,H stride,int indicator) {
    Output *o=&r->out[col];
    EXPECT(!q.define(r->stmt,&r->defs[col],r->err,col+1,o->data,stride,type,
                     indicator ? o->indicator : NULL,o->length,o->rcode,0));
    EXPECT(r->defs[col]);
    return 0;
}

static int fetch(Reader *r,U n,int use_fetch2) {
    return use_fetch2 ? q.fetch2(r->stmt,r->err,n,2,0,0) : q.fetch(r->stmt,r->err,n,2,0);
}

static int eof(Reader *r,U total) {
    Output saved[COLS];
    memcpy(saved,r->out,sizeof(saved));
    for (int i=0;i<2;i++) {
        EXPECT(fetch(r,BATCH,i)==100 && !counts(r,0,total));
        EXPECT(!memcmp(saved,r->out,sizeof(saved)));
    }
    return 0;
}

// Fixed OCI bytes, independent of the transport and conversion code.
static void expected_row(Output *out,U row,U id,H type,H stride,int updated) {
    static const unsigned char amount[]={0x3e,0x59,0x46,0x66};
    static const unsigned char changed[]={0xc1,0x08,0x1a}; // 7.25
    static const unsigned char date[]={0x78,0x7c,0x02,0x1d,0x18,0x3c,0x3c};
    out[ID].data[22*row]=0xc1;
    out[ID].data[22*row+1]=id+1;
    out[ID].length[row]=2;
    for (U i=0;i<COLS;i++) {
        out[i].indicator[row]=(id==10 && i!=ID) ? -1 : 0;
        out[i].rcode[row]=0;
    }
    if (id==10) {
        out[AMOUNT].length[row]=out[D].length[row]=0;
        return;
    }
    unsigned char *dest=out[AMOUNT].data+stride*row;
    int first=updated && id==1;
    H len=first ? sizeof(changed) : sizeof(amount);
    if (type==SQLT_VNU) *dest++=len;
    memcpy(dest,first ? changed : amount,len);
    out[AMOUNT].length[row]=len+(type==SQLT_VNU);
    memcpy(out[D].data+7*row,date,sizeof(date));
    out[D].length[row]=sizeof(date);
}

static int columns(Reader *r,H type,H stride) {
    EXPECT(!define(r,ID,SQLT_NUM,22,1));
    EXPECT(!define(r,AMOUNT,type,stride,1));
    return define(r,D,SQLT_DAT,7,1);
}

static int fetch_all(Reader *r,H type,H stride,int use_fetch2,int updated) {
    for (U total=0;total<10;total+=BATCH) {
        Output expected[COLS];
        memset(expected,0x55,sizeof(expected));
        memset(r->out,0x55,sizeof(r->out));
        U n=total==9 ? 1 : BATCH;
        for (U i=0;i<n;i++) expected_row(expected,i,total+i+1,type,stride,updated);
        EXPECT(fetch(r,BATCH,use_fetch2)==(n==BATCH ? 0 : 100));
        EXPECT(!counts(r,n,total+n));
        EXPECT(!memcmp(r->out,expected,sizeof(expected)));
    }
    return eof(r,10);
}

static int read_all(Reader *r,H type,H stride,int use_fetch2,int updated) {
    EXPECT(!execute(r));
    return fetch_all(r,type,stride,use_fetch2,updated);
}

static int error_code(Reader *r,I expected) {
    unsigned char message[256];
    I code=0;
    EXPECT(!api.get(r->err,1,NULL,&code,message,sizeof(message),2) && code==expected);
    return 0;
}

// The last row of [8,9,10] overflows a one-byte ID or lacks a NULL indicator.
// No part of the batch may be published. The next read must require Execute.
static int rejected_batch(Reader *r,U col) {
    if (col==ID) EXPECT(!define(r,ID,SQLT_CHR,1,1));
    else if (col==AMOUNT) EXPECT(!define(r,AMOUNT,SQLT_NUM,22,0));
    else EXPECT(!define(r,D,SQLT_DAT,7,0));
    EXPECT(!execute(r));
    EXPECT(!fetch(r,3,0) && !counts(r,3,3));
    EXPECT(!fetch(r,3,0) && !counts(r,3,6));
    EXPECT(!fetch(r,1,0) && !counts(r,1,7));
    Output untouched[COLS];
    memset(untouched,0xa5,sizeof(untouched));
    memset(r->out,0xa5,sizeof(r->out));
    EXPECT(fetch(r,BATCH,1)==-1 && !error_code(r,8));
    EXPECT(!counts(r,0,7) && !memcmp(r->out,untouched,sizeof(untouched)));
    EXPECT(fetch(r,BATCH,0)==-1 && !error_code(r,4));
    EXPECT(!counts(r,0,7) && !memcmp(r->out,untouched,sizeof(untouched)));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    int snapshot=argc==3 && !wcscmp(argv[2],L"snapshot");
    int joint=argc==3 && !wcscmp(argv[2],L"joint");
    int reopened=argc==3 && !wcscmp(argv[2],L"reopened");
    EXPECT(argc==2 || snapshot || joint || reopened);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&api) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    P env=NULL,server=NULL,err=NULL;
    EXPECT(!api.env(&env,3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!api.alloc(env,&server,8,0,NULL) && !api.alloc(env,&err,2,0,NULL));
    EXPECT(!api.attach(server,err,local_target,TARGET_BYTES,0));

    // Two active services force temporary descriptions and another P before E.
    Reader readers[2]={0};
    for (U i=0;i<2;i++) EXPECT(!start(&readers[i],env,server,err));
    for (U i=0;i<2;i++) {
        EXPECT(!q.prepare(readers[i].stmt,err,query,sizeof(query)-1,1,0));
        EXPECT(!metadata(&readers[i]));
    }
    Reader *r=&readers[0];
    EXPECT(!columns(r,SQLT_NUM,21));
    // JDBC has updated one row but has not yet committed. A second Execute
    // pins the same original rows until the cursor is consumed after COMMIT.
    if (joint) EXPECT(!read_all(r,SQLT_NUM,21,0,0));
    if (snapshot || joint) {
        EXPECT(!execute(r));
        puts("SNAPSHOT");
        EXPECT(!fflush(stdout) && getchar()=='C');
        if (snapshot) EXPECT(!eof(r,0));
        else EXPECT(!fetch_all(r,SQLT_NUM,21,1,0));
    }
    int updated=joint || reopened;
    EXPECT(!read_all(r,SQLT_NUM,21,0,updated));
    EXPECT(!columns(&readers[1],SQLT_VNU,22));
    EXPECT(!read_all(&readers[1],SQLT_VNU,22,1,updated));
    EXPECT(!columns(r,SQLT_NUM,22));
    EXPECT(!read_all(r,SQLT_NUM,22,1,updated));
    for (U col=0;col<COLS;col++) {
        EXPECT(!rejected_batch(r,col));
        EXPECT(!columns(r,SQLT_NUM,22));
        EXPECT(!read_all(r,SQLT_NUM,22,0,updated));
    }
    for (U i=0;i<2;i++) {
        EXPECT(!api.drop(readers[i].stmt,4));
        EXPECT(!q.end(readers[i].svc,err,readers[i].user,0));
    }
    EXPECT(!s.detach(server,err,0) && !api.drop(env,1));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL typed table x86");
    return 0;
}
