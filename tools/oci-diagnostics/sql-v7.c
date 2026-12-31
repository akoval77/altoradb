// ALT-114. Exercise the exported Win32 OCI interface, including short batches.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_CHR=1, SQLT_NUM=2, SQLT_INT=3, SQLT_FLT=4, SQLT_STR=5,
       SQLT_VNU=6, SQLT_DAT=12, SQLT_UIN=68 };
typedef struct {
    Api api;
    SessionApi s;
    Sql q;
    P svc,stmt,err;
    U unit;
} Test;

// Fixed reference bytes from wave23-oci/check.py, independent of the DLL.
static const char query[]=
    "select cast(-12.305 as number(5,2)) as C0,"
    "to_date('2024-02-29 23:59:59','YYYY-MM-DD HH24:MI:SS') as C1,"
    "cast(null as number(5,2)) as C2,"
    "cast(null as date) as C3,"
    "cast(0 as number(38,37)) as C4,"
    "cast(12.300 as number(5,3)) as C5,"
    "cast(-0.001 as number(3,3)) as C6,"
    "cast(0.00000000000000000000000000000000000001 as number(38,38)) as C7,"
    "cast(9999999999999999999999999999999999999.9 as number(38,1)) as C8,"
    "cast(-9999999999999999999999999999999999999.9 as number(38,1)) as C9,"
    "to_date('0001-01-01 00:00:00','YYYY-MM-DD HH24:MI:SS') as C10,"
    "to_date('9999-12-31 23:59:59','YYYY-MM-DD HH24:MI:SS') as C11 from dual";
static const struct {
    H type,precision,scale,length;
    unsigned char bytes[21];
} cells[]={
    {SQLT_NUM,5,2,4,{0x3e,0x59,0x46,0x66}},
    {SQLT_DAT,0,0,7,{0x78,0x7c,0x02,0x1d,0x18,0x3c,0x3c}},
    {SQLT_NUM,5,2,0,{0}},
    {SQLT_DAT,0,0,0,{0}},
    {SQLT_NUM,38,37,1,{0x80}},
    {SQLT_NUM,5,3,3,{0xc1,0x0d,0x1f}},
    {SQLT_NUM,3,3,3,{0x40,0x5b,0x66}},
    {SQLT_NUM,38,38,2,{0xae,0x02}},
    {SQLT_NUM,38,1,21,{0xd3,0x0a,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x64,0x5b}},
    {SQLT_NUM,38,1,21,{0x2c,0x5c,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x02,0x0b}},
    {SQLT_DAT,0,0,7,{0x64,0x65,0x01,0x01,0x01,0x01,0x01}},
    {SQLT_DAT,0,0,7,{0xc7,0xc7,0x0c,0x1f,0x18,0x3c,0x3c}},
};

typedef struct {
    unsigned char data[2*22];
    int16_t indicator[2];
    H length[2],rcode[2];
} Output;

// All SQL is ASCII. Bound text below exercises both client encodings.
static int prepare(Test t,const char *sql) {
    if (t.unit==1) return t.q.prepare(t.stmt,t.err,(const unsigned char *)sql,strlen(sql),1,0);
    WCHAR wide[1024];
    int n=MultiByteToWideChar(1251,0,sql,-1,wide,ARRAYSIZE(wide));
    EXPECT(n>1);
    return t.q.prepare(t.stmt,t.err,(const unsigned char *)wide,2*(n-1),1,0);
}

static int execute(Test t) {
    return t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0);
}

static int error_code(Test t,I expected) {
    unsigned char message[256];
    I code=0;
    EXPECT(!t.api.get(t.err,1,NULL,&code,message,sizeof(message),2) && code==expected);
    return 0;
}

static int counts(Test t,U fetched,U total) {
    U value=UINT32_MAX;
    EXPECT(!t.s.read(t.stmt,4,&value,NULL,197,t.err) && value==fetched);
    EXPECT(!t.s.read(t.stmt,4,&value,NULL,9,t.err) && value==total);
    return 0;
}

static int metadata(Test t) {
    U count=0;
    EXPECT(!t.s.read(t.stmt,4,&count,NULL,18,t.err) && count==ARRAYSIZE(cells));
    for (U i=0;i<count;i++) {
        P param=NULL;
        EXPECT(!t.q.param(t.stmt,4,t.err,&param,i+1) && param);
        const unsigned char *name=NULL;
        U bytes=0;
        char label[8];
        int n=snprintf(label,sizeof(label),"C%u",i);
        EXPECT(!t.s.read(param,53,&name,&bytes,4,t.err) && name && bytes==n*t.unit);
        for (U j=0;j<bytes;j++)
            EXPECT(name[j]==(j%t.unit ? 0 : label[j/t.unit]));
        const struct { U attr,width,value; } fields[]={
            {1,2,cells[i].type==SQLT_DAT ? 7u : 22u},{2,2,cells[i].type},
            {5,2,cells[i].precision},{6,1,cells[i].scale},{7,1,!cells[i].length},
            {286,2,0},{31,2,0},{32,1,0}
        };
        for (U j=0;j<ARRAYSIZE(fields);j++) {
            unsigned char actual[6],expected[6];
            memset(actual,0xa5,sizeof(actual));
            memset(expected,0xa5,sizeof(expected));
            memcpy(expected+1,&fields[j].value,fields[j].width);
            EXPECT(!t.s.read(param,53,actual+1,&bytes,fields[j].attr,t.err));
            EXPECT(bytes==fields[j].width && !memcmp(actual,expected,sizeof(actual)));
        }
        EXPECT(!t.q.free_desc(param,53));
    }
    return 0;
}

static int define(Test t,P *handle,U pos,Output *out,H type,I stride,int indicator) {
    return t.q.define(t.stmt,handle,t.err,pos,out->data,stride,type,
                      indicator ? out->indicator : NULL,out->length,out->rcode,0);
}

// Invalid replacements must leave both the handle and its previous target intact.
static int reject_defines(Test t,P *handles,Output *unused) {
    static const struct { U pos; H type; I size; } invalid[]={
        {1,SQLT_NUM,20},{1,SQLT_NUM,23},{1,SQLT_VNU,21},{1,SQLT_VNU,23},
        {1,SQLT_CHR,22},{1,SQLT_STR,22},{1,SQLT_INT,4},{1,SQLT_UIN,4},
        {1,SQLT_FLT,8},{1,SQLT_DAT,7},{2,SQLT_DAT,6},{2,SQLT_DAT,8},
        {2,SQLT_CHR,22},{2,SQLT_STR,22},{2,SQLT_NUM,22},{2,SQLT_VNU,22},
        {2,SQLT_INT,4},{2,SQLT_UIN,4},{2,SQLT_FLT,8},
        {3,SQLT_NUM,0},{4,SQLT_DAT,-1}
    };
    for (U i=0;i<ARRAYSIZE(invalid);i++) {
        U pos=invalid[i].pos;
        P previous=handles[pos-1];
        EXPECT(define(t,&previous,pos,unused,invalid[i].type,invalid[i].size,1)==-1);
        EXPECT(previous==handles[pos-1] && !error_code(t,6));
    }
    return 0;
}

static int failed_fetch(Test t) {
    EXPECT(t.q.fetch2(t.stmt,t.err,2,2,0,0)==-1 && !error_code(t,8));
    EXPECT(!counts(t,0,0));
    EXPECT(t.q.fetch(t.stmt,t.err,2,2,0)==-1 && !error_code(t,4));
    return counts(t,0,0);
}

static int exact(Test t) {
    EXPECT(!prepare(t,query) && !metadata(t));
    EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,16));
    EXPECT(!metadata(t) && !counts(t,0,0));
    EXPECT(t.q.fetch(t.stmt,t.err,2,2,0)==-1 && !error_code(t,4));
    P handles[ARRAYSIZE(cells)]={0};
    Output batch[ARRAYSIZE(cells)],expected[ARRAYSIZE(cells)],unused;
    memset(&unused,0x55,sizeof(unused));
    for (U pass=0;pass<3;pass++) {
        H numeric=pass==1 ? SQLT_VNU : SQLT_NUM;
        H stride=pass ? 22 : 21;
        memset(batch,0x55,sizeof(batch));
        memset(expected,0x55,sizeof(expected));
        for (U i=0;i<ARRAYSIZE(cells);i++) {
            int date=cells[i].type==SQLT_DAT;
            EXPECT(!define(t,&handles[i],i+1,&batch[i],date ? SQLT_DAT : numeric,date ? 7 : stride,1));
            EXPECT(handles[i]);
        }
        if (!pass) {
            EXPECT(!reject_defines(t,handles,&unused));
            // C2 and C3 are typed NULLs. Both failures follow valid cells.
            for (U i=2;i<=3;i++) {
                H type=cells[i].type,bytes=i==2 ? stride : 7;
                EXPECT(!define(t,&handles[i],i+1,&batch[i],type,bytes,0));
                EXPECT(!execute(t) && !failed_fetch(t));
                EXPECT(!memcmp(batch,expected,sizeof(batch)));
                EXPECT(!define(t,&handles[i],i+1,&batch[i],type,bytes,1));
            }
        }
        EXPECT(!execute(t) && !metadata(t) && !counts(t,0,0));
        EXPECT(!memcmp(batch,expected,sizeof(batch)));
        for (U i=0;i<ARRAYSIZE(cells);i++) {
            H len=cells[i].length;
            U prefix=len && cells[i].type==SQLT_NUM && numeric==SQLT_VNU;
            Output *out=&expected[i];
            if (prefix) out->data[0]=len;
            memcpy(out->data+prefix,cells[i].bytes,len);
            out->indicator[0]=len ? 0 : -1;
            out->length[0]=len+prefix;
            out->rcode[0]=0;
        }
        int rc=pass==1 ? t.q.fetch(t.stmt,t.err,2,2,0) : t.q.fetch2(t.stmt,t.err,2,2,0,0);
        EXPECT(rc==100 && !counts(t,1,1));
        EXPECT(!memcmp(batch,expected,sizeof(batch)));
        EXPECT(t.q.fetch(t.stmt,t.err,2,2,0)==100 && !counts(t,0,1));
        EXPECT(t.q.fetch2(t.stmt,t.err,2,2,0,0)==100 && !counts(t,0,1));
        EXPECT(!memcmp(batch,expected,sizeof(batch)));
        for (U i=0;i<sizeof(unused);i++) EXPECT(((unsigned char *)&unused)[i]==0x55);
    }
    return 0;
}

// Combine exact output with legacy inputs. Each Cyrillic letter is two UTF-8
// bytes. Appending one ASCII byte crosses the CAST or wire limit respectively.
static int mixed(Test t,U width) {
    const char *sql=width==16
        ? "select cast(-12.305 as number(5,2)),cast(:p as varchar2(16)),:k from dual"
        : "select cast(-12.305 as number(5,2)),cast(:p as varchar2(4000)),:k from dual";
    EXPECT(!prepare(t,sql));
    unsigned char text[4002];
    H len=width/2*t.unit;
    for (U i=0;i<len;i+=t.unit)
        memcpy(text+i,t.unit==2 ? (P)L"ё" : (P)"\xb8",t.unit);
    memcpy(text+len,t.unit==2 ? (P)L"x" : (P)"x",t.unit);
    I input=128;
    P p=NULL,k=NULL;
    EXPECT(!t.q.bypos(t.stmt,&p,t.err,1,text,sizeof(text),SQLT_CHR,NULL,&len,NULL,0,NULL,0));
    EXPECT(!t.q.bypos(t.stmt,&k,t.err,2,&input,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));

    struct {
        Output exact,integer;
        unsigned char value[2*4000];
        int16_t ind[2];
        H lengths[2],codes[2];
    } batch,before;
    P defs[3]={0};
    memset(&batch,0x55,sizeof(batch));
    memcpy(&before,&batch,sizeof(batch));
    EXPECT(!define(t,&defs[0],1,&batch.exact,SQLT_NUM,22,1));
    EXPECT(!t.q.define(t.stmt,&defs[1],t.err,2,batch.value,len,SQLT_CHR,
                       batch.ind,batch.lengths,batch.codes,0));
    EXPECT(define(t,&defs[2],3,&batch.integer,SQLT_DAT,7,1)==-1 && !defs[2]);
    EXPECT(!define(t,&defs[2],3,&batch.integer,SQLT_INT,1,1));
    // The last integer overflows after the exact and text cells were staged.
    EXPECT(!execute(t) && !failed_fetch(t) && !memcmp(&batch,&before,sizeof(batch)));
    EXPECT(!define(t,&defs[2],3,&batch.integer,SQLT_INT,4,1));
    for (U pass=0;pass<3;pass++) {
        if (pass==1) {
            len+=t.unit;
            EXPECT(execute(t)==-1 && !error_code(t,7) && !counts(t,0,0));
            EXPECT(t.q.fetch(t.stmt,t.err,1,2,0)==-1 && !error_code(t,4));
            len-=t.unit;
            continue;
        }
        input++;
        EXPECT(!execute(t) && !t.q.fetch(t.stmt,t.err,1,2,0) && !counts(t,1,1));
        EXPECT(!batch.ind[0] && !batch.codes[0] && batch.lengths[0]==len);
        EXPECT(!memcmp(batch.value,text,len) && batch.value[len]==0x55);
        EXPECT(!memcmp(batch.integer.data,&input,4) && batch.integer.length[0]==4);
        EXPECT(!memcmp(batch.exact.data,cells[0].bytes,4) && batch.exact.length[0]==4);
        EXPECT(t.q.fetch2(t.stmt,t.err,1,2,0,0)==100 && !counts(t,0,1));
    }
    return 0;
}

static int run(Api api,SessionApi s,Sql q,U unit) {
    P env=NULL,server=NULL,user=NULL,stmt=NULL,svc=NULL,err=NULL;
    EXPECT(!api.env(&env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!api.alloc(env,&server,8,0,NULL) && !api.alloc(env,&svc,3,0,NULL));
    EXPECT(!api.alloc(env,&user,9,0,NULL) && !api.alloc(env,&err,2,0,NULL));
    EXPECT(!api.alloc(env,&stmt,4,0,NULL));
    const unsigned char *target=unit==2 ? (const unsigned char *)L"127.0.0.1:1/ALTORA_P0" : local_target;
    EXPECT(!api.attach(server,err,target,TARGET_BYTES*unit,0));
    EXPECT(!s.set(svc,3,server,0,6,err));
    EXPECT(!s.set(user,9,unit==2 ? (P)L"altora" : (P)"altora",6*unit,22,err));
    EXPECT(!s.begin(svc,err,user,1,0));
    Test t={api,s,q,svc,stmt,err,unit};
    Test neighbor=t;
    EXPECT(!api.alloc(env,&neighbor.stmt,4,0,NULL));
    EXPECT(!prepare(neighbor,"select 23 as n from dual"));
    P def=NULL;
    I value=0;
    EXPECT(!q.define(neighbor.stmt,&def,err,1,&value,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!execute(neighbor));
    EXPECT(!exact(t));
    EXPECT(!mixed(t,16) && !mixed(t,4000));
    EXPECT(!q.fetch(neighbor.stmt,err,1,2,0) && value==23 && !counts(neighbor,1,1));
    EXPECT(!api.drop(neighbor.stmt,4) && !api.drop(stmt,4));
    EXPECT(!q.end(svc,err,user,0) && !s.detach(server,err,0));
    return api.drop(env,1);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api api;
    SessionApi s;
    Sql q;
    EXPECT(dll && !bind_api(dll,&api) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!run(api,s,q,1) && !run(api,s,q,2));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL exact x86");
    return 0;
}
