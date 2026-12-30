// Standalone x86 caller. The only database API linked at runtime is the DLL.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static Api api;
static Sql sql;
static SessionApi session;
static int (__cdecl *commit)(P,P,U),(__cdecl *rollback)(P,P,U);
static U unit;

typedef LoginHandles TableSession;
typedef struct {
    TableSession *db;
    P stmt;
    unsigned op;
    I id,grp;
    unsigned char label[32];
    int16_t indicator;
    H length;
} TablePlan;
#include "table-scenario.h"

// Convert the UTF-8 fixture independently of the DLL. No trailing NUL in binds.
static int encode(const char *text,unsigned char *buf,U capacity,H *length) {
    wchar_t wide[128];
    int n=MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,text,-1,wide,ARRAYSIZE(wide));
    EXPECT(n>1);
    n--;
    if (unit==2) {
        EXPECT(n*unit<=capacity);
        *length=n*unit;
        memcpy(buf,wide,*length);
    } else {
        BOOL replaced=FALSE;
        n=WideCharToMultiByte(1251,WC_NO_BEST_FIT_CHARS,wide,n,(char *)buf,capacity,NULL,&replaced);
        EXPECT(n>0 && !replaced);
        *length=n;
    }
    return 0;
}

static int start(TableSession *db) {
    EXPECT(!api.env(&db->env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!api.alloc(db->env,&db->server,8,0,NULL) && !api.alloc(db->env,&db->error,2,0,NULL));
    EXPECT(!api.alloc(db->env,&db->svc,3,0,NULL) && !api.alloc(db->env,&db->session,9,0,NULL));
    unsigned char buf[64];
    H n;
    EXPECT(!encode(LOCAL_TARGET,buf,sizeof(buf),&n));
    EXPECT(!api.attach(db->server,db->error,buf,n,0));
    EXPECT(!session.set(db->svc,3,db->server,0,6,db->error));
    EXPECT(!encode("altora",buf,sizeof(buf),&n));
    EXPECT(!session.set(db->session,9,buf,n,22,db->error));
    return session.begin(db->svc,db->error,db->session,1,0);
}

static int finish(TableSession *db) {
    EXPECT(!sql.end(db->svc,db->error,db->session,0));
    EXPECT(!session.detach(db->server,db->error,0));
    return api.drop(db->env,1);
}

static int result(TableSession *db,int rc,const char *reason) {
    if (!reason) return rc;
    unsigned char message[256],expected[256];
    char text[100];
    H n;
    I code=0;
    snprintf(text,sizeof(text),"ALT-00007: Query failed. %s",reason);
    EXPECT(!encode(text,expected,sizeof(expected),&n));
    memset(expected+n,0,unit);
    EXPECT(rc==-1 && !api.get(db->error,1,NULL,&code,message,sizeof(message),2));
    EXPECT(code==7 && !memcmp(message,expected,n+unit));
    return 0;
}

static int prepare(TableSession *db,P *stmt,const char *text,const char *error) {
    unsigned char buf[256];
    H n;
    EXPECT(!encode(text,buf,sizeof(buf),&n));
    EXPECT(!api.alloc(db->env,stmt,4,0,NULL));
    return result(db,sql.prepare(*stmt,db->error,buf,n,1,0),error);
}

static int attr(P target,U type,P err,U key,U width,U expected) {
    U size=0,value=0;
    EXPECT(!session.read(target,type,&value,&size,key,err));
    EXPECT(size==width && value==expected);
    return 0;
}

static int describe(TablePlan *p,U width) {
    P err=p->db->error;
    const char *const names[]={"ID","LABEL","GRP"};
    for (U i=0;i<3;i++) {
        P param=NULL,name=NULL;
        U bytes=0;
        unsigned char expected[16];
        H n;
        EXPECT(!sql.param(p->stmt,4,err,&param,i+1));
        EXPECT(!encode(names[i],expected,sizeof(expected),&n));
        EXPECT(!session.read(param,53,&name,&bytes,4,err));
        EXPECT(name && bytes==n && !memcmp(name,expected,n));
        EXPECT(!attr(param,53,err,2,2,i==1 ? 1 : 2)); // DATA_TYPE
        EXPECT(!attr(param,53,err,1,2,i==1 ? width*unit : 22));
        EXPECT(!attr(param,53,err,286,2,i==1 ? width : 0));
        EXPECT(!attr(param,53,err,5,2,i==1 ? 0 : 19));
        EXPECT(!attr(param,53,err,6,1,0));
        EXPECT(!attr(param,53,err,31,2,i==1 ? (unit==2 ? 1000 : 171) : 0));
        EXPECT(!sql.free_desc(param,53));
    }
    return 0;
}

static int release(TablePlan *p) {
    return api.drop(p->stmt,4);
}

static int plan(TablePlan *p,TableSession *db,enum TableOp op,unsigned width) {
    P err=db->error,d=NULL,binds[3]={0};
    p->db=db;
    p->op=op;
    int absent=is_query(op) && !width;
    EXPECT(!prepare(db,&p->stmt,statements[op],absent ? "NO_TABLE" : NULL));
    if (absent) return release(p);
    P st=p->stmt;
    EXPECT(!attr(st,4,err,190,4,bind_count[op]));
    EXPECT(!attr(st,4,err,18,4,is_query(op) ? 3 : 0));
    if (is_query(op)) {
        EXPECT(!describe(p,width));
        EXPECT(!sql.define(st,&d,err,1,&p->id,4,3,NULL,NULL,NULL,0));
        EXPECT(!sql.define(st,&d,err,2,p->label,sizeof(p->label),1,&p->indicator,&p->length,NULL,0));
        EXPECT(!sql.define(st,&d,err,3,&p->grp,4,3,NULL,NULL,NULL,0));
    }
    if (op==ADD_ROW || op==REMOVE_ROW)
        EXPECT(!sql.bypos(st,&binds[0],err,1,&p->id,4,3,NULL,NULL,NULL,0,NULL,0));
    if (op==ADD_ROW || op==SET_LABEL) {
        U pos=op==ADD_ROW ? 2 : 1;
        EXPECT(!sql.bypos(st,&binds[pos-1],err,pos,p->label,sizeof(p->label),1,&p->indicator,&p->length,NULL,0,NULL,0));
        EXPECT(!sql.bypos(st,&binds[pos],err,pos+1,&p->grp,4,3,NULL,NULL,NULL,0,NULL,0));
    }
    return 0;
}

static int execute(TablePlan *p,TableRow input,unsigned affected,const char *error) {
    TableSession *db=p->db;
    p->id=input.id;
    p->grp=input.grp;
    p->indicator=input.label ? 0 : -1;
    p->length=0;
    if (input.label) EXPECT(!encode(input.label,p->label,sizeof(p->label),&p->length));
    int rc=sql.execute(db->svc,p->stmt,db->error,!is_query(p->op),0,NULL,NULL,0);
    EXPECT(!result(db,rc,error));
    return attr(p->stmt,4,db->error,9,4,affected);
}

static int next_row(TablePlan *p,const TableRow *expected) {
    p->id=p->grp=-1;
    p->indicator=42;
    p->length=99;
    int rc=sql.fetch(p->stmt,p->db->error,1,2,0);
    EXPECT(rc==(expected ? 0 : 100));
    EXPECT(!attr(p->stmt,4,p->db->error,197,4,expected!=NULL));
    if (!expected) return 0;
    EXPECT(p->id==expected->id && p->grp==expected->grp);
    if (expected->label) {
        unsigned char label[32];
        H length;
        EXPECT(!encode(expected->label,label,sizeof(label),&length));
        EXPECT(!p->indicator && p->length==length && !memcmp(label,p->label,length));
    } else EXPECT(p->indicator==-1 && !p->length);
    return 0;
}

static int command(TableSession *db,const char *text,const char *error) {
    P stmt=NULL;
    EXPECT(!prepare(db,&stmt,text,NULL));
    EXPECT(!result(db,sql.execute(db->svc,stmt,db->error,1,0,NULL,NULL,0),error));
    return api.drop(stmt,4);
}

static int publish(TableSession *db) { return commit(db->svc,db->error,0); }
static int undo(TableSession *db) { return rollback(db->svc,db->error,0); }

static int check_ddl(TableSession *a,TablePlan *reader,const TableRow *before,unsigned n) {
    P stmt=NULL;
    EXPECT(!prepare(a,&stmt,create16,NULL));
    EXPECT(!visible(reader,before,n));
    EXPECT(!result(a,sql.execute(a->svc,stmt,a->error,1,0,NULL,NULL,0),"TABLE_EXISTS"));
    return api.drop(stmt,4);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&api) && !bind_session(dll,&session) && !bind_sql(dll,&sql));
    FARPROC f=GetProcAddress(dll,"OCITransCommit");
    EXPECT(f);
    memcpy(&commit,&f,sizeof(f));
    f=GetProcAddress(dll,"OCITransRollback");
    EXPECT(f);
    memcpy(&rollback,&f,sizeof(f));
    for (unit=1;unit<=2;unit++) {
        TableSession a={0},b={0};
        EXPECT(!start(&a) && !start(&b));
        EXPECT(!lifecycle(&a,&b) && !snapshots(&a,&b));
        EXPECT(!finish(&b) && !finish(&a));
        puts(unit==1 ? "PASS T-007 OCI x86 CP1251" : "PASS T-007 OCI x86 UTF-16");
    }
    EXPECT(FreeLibrary(dll));
    return 0;
}
