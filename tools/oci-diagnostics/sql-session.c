// ALT-65. Exercise login ownership and wire lifetime only through the public DLL.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static Api a;
static SessionApi s;
static Sql q;
static const char single[]="select 7 as n from dual";
static const char sum[]="select :x + :y as n from dual";

static int begin(LoginHandles h) {
    char name[]="altora";
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,name,6,22,h.error));
    return s.begin(h.svc,h.error,h.session,1,0);
}

static int start(LoginHandles *h) {
    EXPECT(!prepare_login(a,h));
    EXPECT(!a.attach(h->server,h->error,local_target,TARGET_BYTES,0));
    return begin(*h);
}

static int extra(LoginHandles *h) {
    EXPECT(!a.alloc(h->env,&h->svc,3,0,NULL));
    EXPECT(!a.alloc(h->env,&h->session,9,0,NULL));
    return begin(*h);
}

static int prepare(P stmt,P err,const char *sql) {
    return q.prepare(stmt,err,(const unsigned char *)sql,strlen(sql),1,0);
}

static int execute(LoginHandles h,P stmt,U mode) {
    return q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,mode);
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

static int no_rows(P stmt,P err) {
    U rows=99;
    EXPECT(!s.read(stmt,4,&rows,NULL,197,err) && !rows);
    return 0;
}

static int plans(void) {
    LoginHandles h={0};
    EXPECT(!start(&h));
    P st[17]={0},def[2]={0},err=h.error;
    I rows[2]={0};
    for (U i=0;i<ARRAYSIZE(st);i++) EXPECT(!a.alloc(h.env,&st[i],4,0,NULL));
    const char *sql[]={"select 1 from dual union all select 2 from dual union all select 3 from dual",
                       "select 8 from dual union all select 9 from dual"};
    for (U i=0;i<2;i++) {
        EXPECT(!prepare(st[i],err,sql[i]));
        EXPECT(!q.define(st[i],&def[i],err,1,&rows[i],4,3,NULL,NULL,NULL,0));
        EXPECT(!execute(h,st[i],0));
        EXPECT(!q.fetch(st[i],err,1,2,0) && rows[i]==(i ? 8 : 1));
    }
    EXPECT(!q.fetch(st[0],err,1,2,0) && rows[0]==2);
    EXPECT(!execute(h,st[1],0));
    EXPECT(!q.fetch(st[1],err,1,2,0) && rows[1]==8);
    EXPECT(prepare(st[1],err,"select )")==-1 && execute(h,st[1],0)==-1);
    EXPECT(!prepare(st[1],err,"select 1 / 0 from dual"));
    EXPECT(execute(h,st[1],0)==-1 && !failure(err,"DIVISION_BY_ZERO"));
    for (U i=2;i<16;i++) EXPECT(!prepare(st[i],err,single));
    EXPECT(prepare(st[16],err,single)==-1 && !failure(err,"STATEMENT_LIMIT"));
    EXPECT(!prepare(st[1],err,single)); // At the limit, R must precede P.
    EXPECT(!a.drop(st[1],4) && !prepare(st[16],err,single));
    EXPECT(!q.fetch(st[0],err,1,2,0) && rows[0]==3);
    EXPECT(q.fetch(st[0],err,1,2,0)==100);
    return a.drop(h.env,1);
}

static int lifecycle(void) {
    for (U i=0;i<7;i++) {
        LoginHandles h={0};
        EXPECT(!start(&h));
        P st=NULL,err=h.error,param=NULL,def=NULL,bind=NULL;
        I value=0;
        EXPECT(!a.alloc(h.env,&st,4,0,NULL));
        EXPECT(!prepare(st,err,"select :x as n from dual"));
        EXPECT(!q.param(st,4,err,&param,1));
        EXPECT(!q.bypos(st,&bind,err,1,&value,4,3,NULL,NULL,NULL,0,NULL,0));
        EXPECT(!q.define(st,&def,err,1,&value,4,3,NULL,NULL,NULL,0));
        EXPECT(!execute(h,st,0));
        if (i==6) {
            EXPECT(!a.drop(h.env,1));
            EXPECT(q.free_desc(param,53)==-2 && a.drop(st,4)==-2);
            continue;
        }
        if (!i) EXPECT(!q.end(h.svc,err,h.session,0));
        if (i==1) EXPECT(!s.detach(h.server,err,0));
        if (i==2) EXPECT(!a.attach(h.server,err,local_target,TARGET_BYTES,0));
        if (i==3) EXPECT(!a.drop(h.server,8) && !a.alloc(h.env,&h.server,8,0,NULL));
        if (i==4) EXPECT(!a.drop(h.svc,3) && !a.alloc(h.env,&h.svc,3,0,NULL));
        if (i==5) EXPECT(!a.drop(h.session,9) && !a.alloc(h.env,&h.session,9,0,NULL));
        EXPECT(q.free_desc(param,53)==-2 && q.fetch(st,err,1,2,0)==-1);
        if (i==1 || i==3) EXPECT(!a.attach(h.server,err,local_target,TARGET_BYTES,0));
        EXPECT(!begin(h) && execute(h,st,0)==-1);
        EXPECT(!prepare(st,err,"select :x as n from dual"));
        EXPECT(q.bypos(st,&bind,err,1,&value,4,3,NULL,NULL,NULL,0,NULL,0)==-2);
        EXPECT(q.define(st,&def,err,1,&value,4,3,NULL,NULL,NULL,0)==-2);
        EXPECT(!a.drop(h.env,1));
    }
    return 0;
}

static int owners(void) {
    LoginHandles h={0};
    EXPECT(!start(&h));
    LoginHandles second=h,third=h;
    P st=NULL,other=NULL,err=h.error,param=NULL;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL) && !a.alloc(h.env,&other,4,0,NULL));
    EXPECT(!prepare(st,err,single) && !extra(&second));
    EXPECT(!prepare(other,err,single) && !q.param(other,4,err,&param,1));
    EXPECT(!extra(&third));
    EXPECT(q.free_desc(param,53)==-2 && execute(second,other,0)==-1);
    EXPECT(!prepare(other,err,single) && !q.param(other,4,err,&param,1));
    EXPECT(!q.end(third.svc,err,third.session,0));
    EXPECT(q.free_desc(param,53)==-2 && execute(second,other,0)==-1);
    EXPECT(!prepare(other,err,single) && !execute(second,other,0));
    EXPECT(execute(h,other,0)==-1 && execute(second,st,0)==-1);
    EXPECT(!execute(h,st,0) && !s.detach(h.server,err,0));
    EXPECT(!a.attach(h.server,err,local_target,TARGET_BYTES,0));
    EXPECT(!begin(h) && !begin(second));
    EXPECT(execute(h,st,0)==-1 && execute(second,other,0)==-1);
    return a.drop(h.env,1);
}

// Repeated provisional descriptions, all resolved on the same second login.
static int metadata(void) {
    LoginHandles h={0};
    EXPECT(!start(&h));
    LoginHandles second=h;
    P st=NULL,err=h.error;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL) && !extra(&second));
    for (U i=0;i<5;i++) {
        P param=NULL,def=NULL,x=NULL,y=NULL;
        I v=8359291,left=3,right=4;
        int16_t indicator=-1;
        H rc=99,length=99;
        char copy[sizeof(sum)];
        memcpy(copy,sum,sizeof(sum));
        EXPECT(!prepare(st,err,copy));
        memset(copy,'!',sizeof(copy));
        EXPECT(!q.param(st,4,err,&param,1));
        EXPECT(!q.bypos(st,&x,err,1,&left,4,3,&indicator,NULL,&rc,0,NULL,0));
        EXPECT(!q.bypos(st,&y,err,2,&right,4,3,NULL,NULL,NULL,0,NULL,0));
        EXPECT(!q.define(st,&def,err,1,&v,4,3,NULL,&length,NULL,0));
        EXPECT(execute(h,st,17)==-1 && execute(h,st,0)==-1);
        if (i<4) {
            indicator=0;
            EXPECT(execute(second,st,0)==-1);
            EXPECT(!failure(err,i==3 ? "STATEMENT_LIMIT" : "METADATA"));
            EXPECT(q.free_desc(param,53)==-2 && execute(second,st,0)==-1);
            EXPECT(q.fetch(st,err,1,2,0)==-1 && v==8359291 && rc==99 && length==99);
            continue;
        }
        EXPECT(!execute(second,st,16) && rc==99 && v==8359291);
        EXPECT(execute(h,st,16)==-1 && !q.end(h.svc,err,h.session,0));
        EXPECT(!q.free_desc(param,53));
        indicator=0;
        EXPECT(!execute(second,st,0) && !rc);
        EXPECT(!q.fetch(st,err,1,2,0) && v==7 && length==4);
        indicator=-1;
        EXPECT(!execute(second,st,16) && !no_rows(st,err));
        U total=99;
        EXPECT(!s.read(st,4,&total,NULL,9,err) && !total);
        EXPECT(q.fetch(st,err,1,2,0)==-1 && v==7);
        indicator=0;
        left=5;
        EXPECT(!execute(second,st,0) && !q.fetch(st,err,1,2,0) && v==9);
    }
    return a.drop(h.env,1);
}

// Inspect re-prepare and fault responses at the exported ABI, not just the C client.
static int blockwire(void) {
    static const char get[]="begin sys.dbms_output.get_line(:s,:rc); end;";
    LoginHandles h={0};
    EXPECT(!start(&h));
    P st=NULL,err=h.error;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL));
    LoginHandles second=h;
    EXPECT(!extra(&second));
    // Four changed descriptions, one good call, then seven damaged or lost replies.
    for (U i=0;i<12;i++) {
        P text=NULL,status=NULL;
        unsigned char buf[16]="untouched";
        I v=8359291;
        int16_t ind[2]={7,8};
        H lengths[2]={20,21},codes[2]={22,23};
        EXPECT(!prepare(st,err,get));
        EXPECT(!q.bypos(st,&text,err,1,buf,sizeof(buf),1,&ind[0],&lengths[0],&codes[0],0,NULL,0));
        EXPECT(!q.bypos(st,&status,err,2,&v,4,3,&ind[1],&lengths[1],&codes[1],0,NULL,0));
        // Invalid mode must not claim this statement for the first login.
        EXPECT(q.execute(h.svc,st,err,1,0,NULL,NULL,16)==-1);
        int result=q.execute(second.svc,st,err,1,0,NULL,NULL,0);
        if (i==4) {
            EXPECT(!result && !ind[0] && !ind[1] && !codes[0] && !codes[1]);
            EXPECT(lengths[0]==2 && lengths[1]==4 && !memcmp(buf,"ok",2) && !v);
            EXPECT(q.execute(h.svc,st,err,1,0,NULL,NULL,0)==-1);
            EXPECT(!q.end(h.svc,err,h.session,0));
            EXPECT(!q.end(second.svc,err,second.session,0) && !begin(second));
            continue;
        }
        EXPECT(result==-1);
        if (i<4) EXPECT(!failure(err,"METADATA"));
        else {
            EXPECT(q.execute(second.svc,st,err,1,0,NULL,NULL,0)==-1);
            EXPECT(prepare(st,err,get)==-1 && !failure(err,"CLOSED"));
            EXPECT(!q.end(second.svc,err,second.session,0) && !begin(second));
        }
        EXPECT(!memcmp(buf,"untouched",10) && v==8359291 && ind[0]==7 && ind[1]==8);
        EXPECT(lengths[0]==20 && lengths[1]==21 && codes[0]==22 && codes[1]==23);
    }
    return a.drop(h.env,1);
}

static int broken(void) {
    LoginHandles h={0},independent={0};
    EXPECT(!start(&h) && !start(&independent));
    P st=NULL,other=NULL,live=NULL,err=h.error;
    EXPECT(!a.alloc(independent.env,&live,4,0,NULL));
    EXPECT(!prepare(live,independent.error,single));
    EXPECT(!a.alloc(h.env,&other,4,0,NULL));
    for (U i=0;i<5;i++) {
        I value=8359291;
        H length=99;
        P def=NULL;
        EXPECT(!a.alloc(h.env,&st,4,0,NULL));
        EXPECT(!prepare(st,err,single) && !prepare(other,err,single));
        EXPECT(!q.define(st,&def,err,1,&value,4,3,NULL,&length,NULL,0));
        EXPECT(!execute(h,other,0));
        if (!i) EXPECT(execute(h,st,0)==-1);
        else if (i==2) EXPECT(!a.drop(st,4));
        else {
            EXPECT(!execute(h,st,0));
            EXPECT(!q.fetch(st,err,1,2,0) && value==7 && length==4);
            value=8359291;
            length=99;
            EXPECT(q.fetch(st,err,1,2,0)==-1);
        }
        if (i!=2) {
            EXPECT(!failure(err,i<2 ? "TRANSPORT" : "PROTOCOL"));
            EXPECT(!no_rows(st,err) && value==8359291 && length==99);
            EXPECT(!a.drop(st,4));
        }
        EXPECT(execute(h,other,0)==-1 && !failure(err,"CLOSED"));
        EXPECT(prepare(other,err,single)==-1 && !failure(err,"CLOSED"));
        EXPECT(!execute(independent,live,0));
        EXPECT(!q.end(h.svc,err,h.session,0) && !begin(h));
    }
    EXPECT(!prepare(other,err,single) && !execute(h,other,0));
    EXPECT(!a.drop(h.env,1));
    return a.drop(independent.env,1);
}

typedef struct {
    LoginHandles h;
    P stmt;
    char op;
} Call;

static DWORD WINAPI worker(void *data) {
    Call *c=data;
    switch (c->op) {
    case 'P': return prepare(c->stmt,c->h.error,single);
    case 'E': return execute(c->h,c->stmt,0);
    case 'F': return q.fetch(c->stmt,c->h.error,1,2,0);
    default: return a.drop(c->stmt,4);
    }
}

static int join(HANDLE thread) {
    DWORD rc;
    EXPECT(WaitForSingleObject(thread,8000)==WAIT_OBJECT_0);
    EXPECT(GetExitCodeThread(thread,&rc) && !rc && CloseHandle(thread));
    return 0;
}

// The peer signals after reading a full request. It withholds its reply until
// another login proves that the main thread got past the checks below.
static int barrier(void) {
    DWORD n;
    char ch;
    EXPECT(ReadFile(GetStdHandle(STD_INPUT_HANDLE),&ch,1,&n,NULL) && n==1 && ch=='!');
    return 0;
}

static int parallel(void) {
    LoginHandles h={0},independent={0};
    EXPECT(!start(&h) && !start(&independent));
    P first=NULL,second=NULL,live=NULL,def=NULL,err=NULL;
    I value=0;
    EXPECT(!a.alloc(h.env,&first,4,0,NULL) && !a.alloc(h.env,&second,4,0,NULL));
    EXPECT(!a.alloc(h.env,&err,2,0,NULL) && !prepare(second,h.error,single));
    EXPECT(!a.alloc(independent.env,&live,4,0,NULL));
    EXPECT(!prepare(live,independent.error,single));
    Call pending={h,first,0},waiting={h,second,'E'};
    waiting.h.error=h.second;
    for (const char *op="PEFR";*op;op++) {
        pending.op=*op;
        HANDLE one=CreateThread(NULL,0,worker,&pending,0,NULL);
        EXPECT(one && !barrier());
        if (*op!='R') {
            EXPECT(a.drop(first,4)==-1 && a.drop(h.error,2)==-1);
            EXPECT(q.end(h.svc,err,h.session,0)==-1);
            EXPECT(s.detach(h.server,err,0)==-1 && a.drop(h.env,1)==-1);
        }
        HANDLE two=CreateThread(NULL,0,worker,&waiting,0,NULL);
        EXPECT(two);
        // An already busy statement cannot be read. Wait for the second
        // caller to pin it before checking that no second frame arrived.
        U count;
        ULONGLONG deadline=GetTickCount64()+3000;
        while (!s.read(second,4,&count,NULL,190,err)) {
            EXPECT(GetTickCount64()<deadline);
            Sleep(1);
        }
        EXPECT(a.drop(second,4)==-1 && a.drop(h.second,2)==-1);
        EXPECT(!execute(independent,live,0));
        EXPECT(!join(one) && !join(two));
        if (*op=='P') EXPECT(!q.define(first,&def,h.error,1,&value,4,3,NULL,NULL,NULL,0));
        if (*op=='F') EXPECT(value==7);
    }
    EXPECT(!a.drop(h.env,1));
    EXPECT(!a.drop(independent.env,1));
    for (U free_env=0;free_env<2;free_env++) {
        EXPECT(!start(&h) && !a.alloc(h.env,&first,4,0,NULL) && !prepare(first,h.error,single));
        Call release={h,first,'R'};
        HANDLE thread=CreateThread(NULL,0,worker,&release,0,NULL);
        EXPECT(thread && !barrier());
        if (free_env) EXPECT(!a.drop(h.env,1));
        else EXPECT(!q.end(h.svc,h.error,h.session,0));
        // The last in-flight R still owns the connection. No C until it returns.
        puts("RELEASED");
        fflush(stdout);
        EXPECT(!join(thread));
        if (!free_env) EXPECT(!a.drop(h.env,1));
    }
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==3);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    if (!wcscmp(argv[2],L"server")) EXPECT(!plans() && !lifecycle() && !owners());
    else if (!wcscmp(argv[2],L"metadata")) EXPECT(!metadata());
    else if (!wcscmp(argv[2],L"blockwire")) EXPECT(!blockwire());
    else if (!wcscmp(argv[2],L"broken")) EXPECT(!broken());
    else EXPECT(!wcscmp(argv[2],L"parallel") && !parallel());
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL shared login x86");
    return 0;
}
