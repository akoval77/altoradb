// ALT-65. Exercise login ownership and wire lifetime only through the public DLL.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static Api a;
static SessionApi s;
static Sql q;
static int (__cdecl *cancel)(P,P);
static int (__cdecl *commit)(P,P,U),(__cdecl *rollback)(P,P,U);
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
static int metadata7(void) {
    LoginHandles h={0};
    EXPECT(!start(&h));
    LoginHandles second=h;
    P st=NULL,err=h.error;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL) && !extra(&second));
    for (U i=0;i<3;i++) {
        P param=NULL;
        EXPECT(!prepare(st,err,"select cast(1 as number(5,2)) as n from dual"));
        EXPECT(!q.param(st,4,err,&param,1));
        EXPECT(execute(second,st,0)==-1 && !failure(err,"METADATA"));
        EXPECT(q.free_desc(param,53)==-2);
    }
    return a.drop(h.env,1);
}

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
    case 'W': return q.execute(c->h.svc,c->stmt,c->h.error,1,0,NULL,NULL,0);
    case 'T': return commit(c->h.svc,c->h.error,0);
    case 'K': return cancel(c->h.svc,c->h.error);
    case 'F': return q.fetch(c->stmt,c->h.error,1,2,0);
    default: return a.drop(c->stmt,4);
    }
}

static int join(HANDLE thread,int expected) {
    DWORD rc;
    EXPECT(WaitForSingleObject(thread,8000)==WAIT_OBJECT_0);
    EXPECT(GetExitCodeThread(thread,&rc) && rc==(DWORD)expected && CloseHandle(thread));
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

// Wait for the second caller to pin its own statement and ERROR.
static int queued(Call waiting,P err) {
    U count;
    ULONGLONG deadline=GetTickCount64()+3000;
    while (!s.read(waiting.stmt,4,&count,NULL,190,err)) {
        EXPECT(GetTickCount64()<deadline);
        Sleep(1);
    }
    EXPECT(a.drop(waiting.stmt,4)==-1 && a.drop(waiting.h.error,2)==-1);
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
    P rid=NULL;
    EXPECT(!q.alloc_desc(h.env,&rid,54,0,NULL));
    Call pending={h,first,0},waiting={h,second,'E'};
    waiting.h.error=h.second;
    for (const char *op="PEFR";*op;op++) {
        pending.op=*op;
        HANDLE one=CreateThread(NULL,0,worker,&pending,0,NULL);
        EXPECT(one && !barrier());
        if (*op!='R') {
            U size=99;
            I code=0;
            unsigned char msg[128];
            EXPECT(s.read(first,4,rid,&size,19,err)==-1 && size==99);
            EXPECT(!a.get(err,1,NULL,&code,msg,sizeof(msg),2) && code==4);
            EXPECT(s.read(second,4,rid,&size,19,h.error)==-2 && size==99);
            EXPECT(a.drop(first,4)==-1 && a.drop(h.error,2)==-1);
            EXPECT(q.end(h.svc,err,h.session,0)==-1);
            EXPECT(s.detach(h.server,err,0)==-1 && a.drop(h.env,1)==-1);
        } else {
            // Free has removed the handle, even while its R is outstanding.
            value=8359291;
            EXPECT(q.fetch(first,err,1,2,0)==-2 && value==8359291);
            EXPECT(a.drop(first,4)==-2);
        }
        HANDLE two=CreateThread(NULL,0,worker,&waiting,0,NULL);
        EXPECT(two);
        EXPECT(!queued(waiting,err));
        EXPECT(!execute(independent,live,0));
        EXPECT(!join(one,0) && !join(two,0));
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
        EXPECT(!join(thread,0));
        if (!free_env) EXPECT(!a.drop(h.env,1));
    }
    return 0;
}

// A and B share ENV and SERVER. The reader (B) stays connected while
// A repeatedly logs back in with the very same SVC and statement handles.
typedef struct {
    LoginHandles writer,reader;
    P update,direct,live,control;
    I key,value,row;
} Pair;

static int pair(Pair *p) {
    EXPECT(!start(&p->reader));
    P env=p->reader.env,def=NULL;
    EXPECT(!a.alloc(env,&p->live,4,0,NULL) && !prepare(p->live,p->reader.error,single));
    EXPECT(!q.define(p->live,&def,p->reader.error,1,&p->row,4,3,NULL,NULL,NULL,0));
    p->writer=p->reader;
    EXPECT(!a.alloc(env,&p->writer.error,2,0,NULL) && !a.alloc(env,&p->control,2,0,NULL));
    EXPECT(!a.alloc(env,&p->update,4,0,NULL) && !a.alloc(env,&p->direct,4,0,NULL));
    return extra(&p->writer);
}

static int bind_update(Pair *p) {
    P key=NULL,value=NULL,err=p->writer.error;
    p->key=7;
    p->value=9;
    EXPECT(!prepare(p->update,err,"update app.t set n=:v where id=:k"));
    EXPECT(!q.bypos(p->update,&value,err,1,&p->value,4,3,NULL,NULL,NULL,0,NULL,0));
    EXPECT(!q.bypos(p->update,&key,err,2,&p->key,4,3,NULL,NULL,NULL,0,NULL,0));
    return 0;
}

static int read_live(Pair *p) {
    p->row=0;
    EXPECT(!execute(p->reader,p->live,0));
    EXPECT(!q.fetch(p->live,p->reader.error,1,2,0) && p->row==7);
    puts("READ");
    fflush(stdout);
    return barrier();
}

static int pinned(LoginHandles h,P busy,P err) {
    EXPECT(a.drop(busy,2)==-1 && cancel(h.svc,busy)==-2);
    EXPECT(q.end(h.svc,err,h.session,0)==-1 && s.detach(h.server,err,0)==-1);
    EXPECT(a.drop(h.svc,3)==-1 && a.drop(h.env,1)==-1);
    return 0;
}

static int writes(void) {
    Pair p={0};
    EXPECT(!pair(&p));
    LoginHandles h=p.writer;
    Call update={h,p.update,'W'},direct={h,p.direct,'W'},interrupt={h,NULL,'K'};
    interrupt.h.error=p.control;
    static const char ddl[]="create table app.t2(id number primary key)";
    // A NULL sql selects OCITransCommit. Each transaction has an E on
    // its channel before the barrier. The queued write cannot be replayed.
    static const struct {const char *sql,*reason;} cases[]={
        {ddl,NULL},{"commit",NULL},{NULL,NULL},{"rollback to missing","NO_SAVEPOINT"},
        {"commit","TRANSPORT"},{NULL,"TRANSPORT"},{"commit","PROTOCOL"},{NULL,"PROTOCOL"},
        {ddl,"TRANSPORT"}
    };
    for (U i=0;i<ARRAYSIZE(cases);i++) {
        if (i) EXPECT(!begin(h));
        EXPECT(!bind_update(&p) && !worker(&update));
        direct.op=cases[i].sql ? 'W' : 'T';
        if (cases[i].sql) EXPECT(!prepare(p.direct,h.error,cases[i].sql));
        HANDLE first=CreateThread(NULL,0,worker,&direct,0,NULL);
        EXPECT(first && !barrier() && !pinned(h,h.error,p.reader.error));
        if (cases[i].sql) EXPECT(a.drop(p.direct,4)==-1);
        Call waiting=update;
        waiting.h.error=h.second;
        HANDLE next=CreateThread(NULL,0,worker,&waiting,0,NULL);
        EXPECT(next && !queued(waiting,p.reader.error));
        EXPECT(cancel(h.svc,p.control)==-1 && !failure(p.control,"NO_REQUEST"));
        EXPECT(!read_live(&p));
        const char *reason=cases[i].reason;
        int closed=reason && strcmp(reason,"NO_SAVEPOINT");
        EXPECT(!join(first,reason ? -1 : 0) && !join(next,closed ? -1 : 0));
        if (reason) EXPECT(!failure(h.error,reason));
        if (closed) EXPECT(!failure(h.second,"CLOSED"));
        EXPECT(rollback(h.svc,h.second,0)==(closed ? -1 : 0));
        if (closed) EXPECT(!failure(h.second,"CLOSED"));
        EXPECT(!read_live(&p));
        EXPECT(!q.end(h.svc,h.error,h.session,0));
    }
    // Reuse the E number across two logins. In the first run K remains
    // in flight even after E and the queued T have both completed.
    for (int late=1;late>=0;late--) {
        EXPECT(!begin(h) && worker(&update)==(DWORD)-1);
        EXPECT(!bind_update(&p) && !prepare(p.direct,h.second,"rollback"));
        HANDLE first=CreateThread(NULL,0,worker,&update,0,NULL);
        EXPECT(first && !barrier());
        direct.op='W';
        direct.h.error=h.second;
        HANDLE next=CreateThread(NULL,0,worker,&direct,0,NULL);
        EXPECT(next && !queued(direct,p.reader.error));
        HANDLE k=CreateThread(NULL,0,worker,&interrupt,0,NULL);
        EXPECT(k && !barrier() && !read_live(&p));
        EXPECT(!join(first,late ? 0 : -1) && !join(next,0));
        if (late) EXPECT(!pinned(h,p.control,p.reader.error) && !read_live(&p));
        else EXPECT(!failure(h.error,"CANCELLED"));
        EXPECT(!join(k,0) && !q.end(h.svc,h.error,h.session,0));
        EXPECT(cancel(h.svc,p.control)==-1 && !read_live(&p));
    }
    return a.drop(h.env,1);
}

static int send_barrier(HMODULE dll) {
    void (__cdecl *arm)(HANDLE,HANDLE,BOOL);
    FARPROC f=GetProcAddress(dll,"arm_barrier");
    EXPECT(f);
    memcpy(&arm,&f,sizeof(f));
    HANDLE waiting=CreateEventW(NULL,FALSE,FALSE,NULL),resume=CreateEventW(NULL,FALSE,FALSE,NULL);
    Pair p={0};
    EXPECT(waiting && resume && !pair(&p));
    LoginHandles h=p.writer;
    Call update={h,p.update,'W'},interrupt={h,NULL,'K'};
    interrupt.h.error=p.control;
    for (int fail=0;fail<=1;fail++) {
        if (fail) EXPECT(!begin(h));
        EXPECT(!bind_update(&p));
        arm(waiting,resume,fail);
        HANDLE first=CreateThread(NULL,0,worker,&update,0,NULL);
        EXPECT(first && !barrier());
        HANDLE k=CreateThread(NULL,0,worker,&interrupt,0,NULL);
        EXPECT(k && WaitForSingleObject(waiting,4000)==WAIT_OBJECT_0);
        EXPECT(!pinned(h,p.control,p.reader.error) && !read_live(&p));
        EXPECT(SetEvent(resume));
        EXPECT(!join(k,fail ? -1 : 0) && !join(first,-1));
        EXPECT(!failure(h.error,fail ? "TRANSPORT" : "CANCELLED"));
        if (fail) {
            EXPECT(!failure(p.control,"NO_REQUEST"));
            EXPECT(worker(&update)==(DWORD)-1 && !failure(h.error,"CLOSED"));
        }
        EXPECT(!q.end(h.svc,h.error,h.session,0));
    }
    EXPECT(CloseHandle(waiting) && CloseHandle(resume));
    return a.drop(h.env,1);
}

// Protocol choice is fixed when the environment is created, before a service
// opens its first channel. A mismatched server must refuse the handshake.
static int wrong_profile(void) {
    LoginHandles h={0};
    P st=NULL,invalid=(P)1;
    EXPECT(!start(&h) && !a.alloc(h.env,&st,4,0,NULL));
    EXPECT(SetEnvironmentVariableW(L"ALTORA_OCI_PROTOCOL",L"88"));
    EXPECT(a.env(&invalid,3,NULL,NULL,NULL,NULL,0,NULL)==-1 && !invalid);
    EXPECT(prepare(st,h.error,"select 1 from dual")==-1 && !failure(h.error,"BAD_VERSION"));
    return a.drop(h.env,1);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==3);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    FARPROC f=GetProcAddress(dll,"OCIBreak");
    EXPECT(f);
    memcpy(&cancel,&f,sizeof(f));
    f=GetProcAddress(dll,"OCITransCommit");
    EXPECT(f);
    memcpy(&commit,&f,sizeof(f));
    f=GetProcAddress(dll,"OCITransRollback");
    EXPECT(f);
    memcpy(&rollback,&f,sizeof(f));
    if (!wcscmp(argv[2],L"server")) EXPECT(!plans() && !lifecycle() && !owners());
    else if (!wcscmp(argv[2],L"wrong-profile")) EXPECT(!wrong_profile());
    else if (!wcscmp(argv[2],L"metadata7")) EXPECT(!metadata7());
    else if (!wcscmp(argv[2],L"metadata")) EXPECT(!metadata());
    else if (!wcscmp(argv[2],L"blockwire")) EXPECT(!blockwire());
    else if (!wcscmp(argv[2],L"broken")) EXPECT(!broken());
    else if (!wcscmp(argv[2],L"send_barrier")) EXPECT(!send_barrier(dll));
    else EXPECT(!wcscmp(argv[2],L"parallel") && !parallel() && !writes());
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL shared login x86");
    return 0;
}
