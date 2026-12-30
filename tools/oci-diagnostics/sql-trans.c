// Independent x86 caller. All data is synthetic and local to the test server.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { CHR=1, INT32_TYPE=3, STR=5 };
static Api a;
static SessionApi s;
static Sql q;
static LoginHandles h;
static int (__cdecl *commit)(P,P,U),(__cdecl *rollback)(P,P,U);
static U unit;
#define TEXT_PTR(str) (unit==2 ? (P)L##str : (P)str)
#define PREPARE(st,str) q.prepare(st,h.error,TEXT_PTR(str),(sizeof(str)-1)*unit,1,0)

static int start(P *svc,P *session) {
    EXPECT(!a.alloc(h.env,svc,3,0,NULL) && !a.alloc(h.env,session,9,0,NULL));
    EXPECT(!s.set(*svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(*session,9,TEXT_PTR("altora"),6*unit,22,h.error));
    return s.begin(*svc,h.error,*session,1,0);
}

static int failure(I expected,const char *reason) {
    unsigned char msg[256];
    I code=0;
    EXPECT(!a.get(h.error,1,NULL,&code,msg,sizeof(msg),2) && code==expected);
    if (reason) {
        char text[100];
        snprintf(text,sizeof(text),"ALT-00007: Query failed. %s",reason);
        for (U i=0;i<=strlen(text);i++) EXPECT(msg[i*unit]==text[i]);
    }
    return 0;
}

static int metadata(P st,U type,U binds,U affected) {
    const U attr[][3]={{24,2,type},{18,4,0},{190,4,binds},{9,4,affected},{197,4,0}};
    for (U i=0;i<ARRAYSIZE(attr);i++) {
        U n=0,size=0;
        EXPECT(!s.read(st,4,&n,&size,attr[i][0],h.error));
        EXPECT(size==attr[i][1] && n==attr[i][2]);
    }
    return 0;
}

static int execute(P svc,P st) {
    return q.execute(svc,st,h.error,1,0,NULL,NULL,0);
}

static int reject_modes(P svc,P st) {
    EXPECT(q.execute(svc,st,h.error,0,0,NULL,NULL,16)==-1);
    EXPECT(q.execute(svc,st,h.error,1,0,NULL,NULL,16)==-1);
    EXPECT(q.execute(svc,st,h.error,0,0,NULL,NULL,0)==-1);
    EXPECT(q.execute(svc,st,h.error,2,0,NULL,NULL,0)==-1);
    EXPECT(q.execute(svc,st,h.error,1,1,NULL,NULL,0)==-1);
    EXPECT(q.execute(svc,st,h.error,1,0,st,NULL,0)==-1);
    EXPECT(q.execute(svc,st,h.error,1,0,NULL,st,0)==-1);
    EXPECT(q.execute(svc,st,h.error,1,0,NULL,NULL,32)==-1 && !failure(3,NULL));
    return 0;
}

// Fresh cursor on the requested login. A negative length means NULL.
static int visible(P svc,U rows,const void *first,I length) {
    P st=NULL,d=NULL;
    I id=0;
    int16_t ind=0;
    H n=0;
    unsigned char label[8000];
    EXPECT(!a.alloc(h.env,&st,4,0,NULL));
    EXPECT(!PREPARE(st,"select id,label from app.t_trans order by id"));
    EXPECT(!q.define(st,&d,h.error,1,&id,4,INT32_TYPE,NULL,NULL,NULL,0));
    EXPECT(!q.define(st,&d,h.error,2,label,sizeof(label),CHR,&ind,&n,NULL,0));
    EXPECT(!q.execute(svc,st,h.error,0,0,NULL,NULL,0));
    for (U i=1;i<=rows;i++) {
        EXPECT(!q.fetch(st,h.error,1,2,0) && id==(I)i);
        if (i==1 && length>=0) EXPECT(!ind && n==length && !memcmp(label,first,n));
        else EXPECT(ind==-1 && n==0);
    }
    EXPECT(q.fetch(st,h.error,1,2,0)==100);
    return a.drop(st,4);
}

static int lifecycle(P st) {
    P other=NULL,session=NULL,insert=NULL;
    EXPECT(!start(&other,&session) && !a.alloc(h.env,&insert,4,0,NULL));
    EXPECT(PREPARE(st,"truncate table app.t_trans")==-1);
    EXPECT(PREPARE(st,"create view v as select 1 from dual")==-1);
    EXPECT(!PREPARE(st,"CrEaTe TABLE app.t_trans(id number primary key,label varchar2(4000))"));
    EXPECT(!metadata(st,5,0,0) && !reject_modes(other,st));
    EXPECT(!execute(h.svc,st) && q.fetch(st,h.error,1,2,0)==-1);
    EXPECT(execute(other,st)==-1 && !failure(4,NULL));
    EXPECT(execute(h.svc,st)==-1 && !failure(7,"TABLE_EXISTS"));

    EXPECT(!PREPARE(insert,"insert into app.t_trans values (:id,:label)") && !metadata(insert,4,2,0));
    P key=NULL,value=NULL;
    I id=1;
    H rc=42,n=2*unit;
    int16_t ind=1;
    unsigned char label[8002];
    memcpy(label,unit==2 ? (P)L"ёж" : (P)"\xb8\xe6",n);
    EXPECT(!q.bypos(insert,&key,h.error,1,&id,4,INT32_TYPE,NULL,NULL,&rc,0,NULL,0));
    EXPECT(execute(other,insert)==-1 && !failure(5,NULL));
    EXPECT(q.bypos(insert,&value,h.error,2,label,sizeof(label),CHR,&ind,NULL,NULL,0,NULL,0)==-1);
    EXPECT(!q.byname(insert,&value,h.error,TEXT_PTR(":LaBel"),-1,label,sizeof(label),CHR,&ind,&n,NULL,0,NULL,0));
    EXPECT(execute(other,insert)==-1 && !failure(5,NULL) && rc==42);
    ind=0;
    EXPECT(!reject_modes(other,insert) && rc==42);
    EXPECT(!execute(h.svc,insert) && !rc && !metadata(insert,4,2,1));
    EXPECT(q.fetch2(insert,h.error,1,2,0,0)==-1 && !metadata(insert,4,2,1));
    EXPECT(execute(other,insert)==-1 && !failure(4,NULL));
    EXPECT(commit(h.svc,h.error,1)==-1 && rollback(h.svc,h.error,1)==-1);
    EXPECT(!visible(h.svc,1,label,n) && !visible(other,0,NULL,-1));
    EXPECT(!PREPARE(st,"commit") && !metadata(st,21,0,0) && !reject_modes(other,st));
    EXPECT(!visible(other,0,NULL,-1) && !execute(h.svc,st) && !visible(other,1,label,n));

    id=2;
    ind=-1;
    EXPECT(!execute(h.svc,insert));
    EXPECT(!PREPARE(st,"savepoint keep") && !execute(h.svc,st) && !execute(h.svc,st));
    id=3;
    ind=0;
    n=0;
    EXPECT(!execute(h.svc,insert) && !visible(h.svc,3,label,2*unit));
    EXPECT(!PREPARE(st,"rollback to keep") && !execute(h.svc,st));
    EXPECT(!visible(h.svc,2,label,2*unit) && !visible(other,1,label,2*unit));
    EXPECT(!commit(h.svc,h.error,0) && !visible(other,2,label,2*unit));

    EXPECT(!PREPARE(st,"update app.t_trans set label=:v where id=:key"));
    P v=NULL,k=NULL;
    EXPECT(!q.bypos(st,&v,h.error,1,label,sizeof(label),CHR,NULL,&n,NULL,0,NULL,0));
    EXPECT(!q.bypos(st,&k,h.error,2,&id,4,INT32_TYPE,NULL,NULL,NULL,0,NULL,0));
    EXPECT(!execute(h.svc,st) && !metadata(st,2,2,0));
    id=1;
    for (U i=0;i<2001;i++) memcpy(label+i*unit,unit==2 ? (P)L"ё" : (P)"\xb8",unit);
    n=2001*unit;
    EXPECT(execute(h.svc,st)==-1 && !failure(7,"STRING_LENGTH"));
    n=4001*unit;
    EXPECT(execute(h.svc,st)==-1 && !failure(7,"STRING_LENGTH"));
    n=2000*unit;
    EXPECT(!execute(h.svc,st) && !metadata(st,2,2,1) && !visible(h.svc,2,label,n));
    EXPECT(!rollback(h.svc,h.error,0));
    EXPECT(!visible(h.svc,2,unit==2 ? (P)L"ёж" : (P)"\xb8\xe6",2*unit));

    EXPECT(!PREPARE(st,"update app.t_trans set label=:v where id<=2"));
    v=NULL;
    EXPECT(!q.bypos(st,&v,h.error,1,TEXT_PTR("y"),2*unit,STR,NULL,NULL,NULL,0,NULL,0));
    EXPECT(!execute(h.svc,st) && !metadata(st,2,1,2));
    EXPECT(!PREPARE(st,"rollback") && !metadata(st,17,0,0) && !execute(h.svc,st));
    EXPECT(!PREPARE(st,"delete from app.t_trans where id=2"));
    EXPECT(!execute(h.svc,st) && !metadata(st,3,0,1));
    EXPECT(!execute(h.svc,st) && !metadata(st,3,0,0));
    EXPECT(!commit(h.svc,h.error,0));
    EXPECT(!visible(other,1,unit==2 ? (P)L"ёж" : (P)"\xb8\xe6",2*unit));
    EXPECT(!PREPARE(st,"drop table app.t_trans") && !metadata(st,6,0,0));
    EXPECT(!execute(h.svc,st) && !a.drop(insert,4));
    return q.end(other,h.error,session,0);
}

// The peer checks the exact P/E/R sequence, including one E per valid call.
static int overflow(P st) {
    EXPECT(!PREPARE(st,"insert into t values (:id,:v)"));
    I id=7;
    H rc=55;
    P key=NULL,value=NULL;
    char v[2]={'x','x'};
    EXPECT(!q.bypos(st,&key,h.error,1,&id,4,INT32_TYPE,NULL,NULL,&rc,0,NULL,0));
    EXPECT(!q.bypos(st,&value,h.error,2,v,2,STR,NULL,NULL,NULL,0,NULL,0));
    EXPECT(execute(h.svc,st)==-1 && !failure(5,NULL) && rc==55);
    v[1]=0;
    EXPECT(!reject_modes(h.svc,st) && !execute(h.svc,st));
    EXPECT(!rc && !metadata(st,4,2,UINT32_MAX));
    rc=77;
    EXPECT(execute(h.svc,st)==-1 && !failure(8,NULL) && rc==77);
    EXPECT(!metadata(st,4,2,0) && q.fetch(st,h.error,1,2,0)==-1);
    return rollback(h.svc,h.error,0);
}

static int run(U width,int peer) {
    unit=width;
    memset(&h,0,sizeof(h));
    EXPECT(!a.env(&h.env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!a.alloc(h.env,&h.server,8,0,NULL) && !a.alloc(h.env,&h.error,2,0,NULL));
    EXPECT(!a.attach(h.server,h.error,TEXT_PTR("127.0.0.1:1/ALTORA_P0"),TARGET_BYTES*unit,0));
    EXPECT(!start(&h.svc,&h.session));
    P st=NULL;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL));
    EXPECT(commit(st,h.error,0)==-2 && rollback(h.svc,NULL,0)==-2);
    EXPECT(!(peer ? overflow(st) : lifecycle(st)));
    EXPECT(!q.end(h.svc,h.error,h.session,0));
    EXPECT(commit(h.svc,h.error,0)==-1 && !failure(4,NULL));
    EXPECT(!s.detach(h.server,h.error,0));
    return a.drop(h.env,1);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2 || argc==3);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    FARPROC f=GetProcAddress(dll,"OCITransCommit");
    EXPECT(f);
    memcpy(&commit,&f,sizeof(f));
    f=GetProcAddress(dll,"OCITransRollback");
    EXPECT(f);
    memcpy(&rollback,&f,sizeof(f));
    EXPECT(!run(1,argc==3));
    if (argc==2) EXPECT(!run(2,0));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL transactions x86");
    return 0;
}
