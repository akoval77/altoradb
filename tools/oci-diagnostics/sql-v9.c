// ALT-136. Synthetic DATE inputs through the exported Win32 OCI entry points.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_NUM=2, SQLT_INT=3, SQLT_DAT=12 };
static Api a;
static SessionApi s;
static Sql q;
static LoginHandles h;
static U unit;
#define TEXT_PTR(str) (unit==2 ? (P)L##str : (P)str)
#define PREPARE(st,str) q.prepare(st,h.error,TEXT_PTR(str),(sizeof(str)-1)*unit,1,0)

typedef unsigned char Date[7];
static const Date leap={120,100,2,29,13,35,57};
static const Date first={100,101,1,1,1,1,1};
static const Date last={199,199,12,31,24,60,60};

typedef struct {
    Date data;
    int16_t indicator;
    H length,code;
} Field;

typedef struct {
    P stmt;
    I id;
    Field stamp;
} Reader;

static int failure(I expected) {
    unsigned char msg[256];
    I code=0;
    EXPECT(!a.get(h.error,1,NULL,&code,msg,sizeof(msg),2) && code==expected);
    if (expected==7) {
        static const char text[]="ALT-00007: Query failed. TYPE_MISMATCH";
        for (U i=0;i<sizeof(text);i++) EXPECT(msg[i*unit]==text[i]);
    }
    return 0;
}

static int execute(P st) {
    return q.execute(h.svc,st,h.error,1,0,NULL,NULL,0);
}

static int write_row(P st,Field *input,I expected) {
    U rows=UINT32_MAX;
    input->code=42;
    if (expected) {
        EXPECT(execute(st)==-1 && !failure(expected) && input->code==42);
    } else EXPECT(!execute(st) && !input->code);
    EXPECT(!s.read(st,4,&rows,NULL,9,h.error) && rows==(expected ? 0u : 1u));
    return 0;
}

static int reader(Reader *r) {
    P def=NULL;
    EXPECT(!a.alloc(h.env,&r->stmt,4,0,NULL));
    EXPECT(!PREPARE(r->stmt,"select id,stamp from events order by id"));
    EXPECT(!q.define(r->stmt,&def,h.error,1,&r->id,4,SQLT_INT,NULL,NULL,NULL,0));
    Field *f=&r->stamp;
    return q.define(r->stmt,&def,h.error,2,f->data,7,SQLT_DAT,&f->indicator,&f->length,&f->code,0);
}

static int scan(Reader *r) {
    return q.execute(h.svc,r->stmt,h.error,0,0,NULL,NULL,0);
}

static int check_rows(Reader *r,U count,const unsigned char *const expected[]) {
    for (U i=0;i<count;i++) {
        Field *f=&r->stamp;
        memset(f,0x55,sizeof(*f));
        EXPECT(!q.fetch(r->stmt,h.error,1,2,0) && r->id==(I)i+1 && !f->code);
        if (expected[i]) {
            EXPECT(!f->indicator && f->length==7 && !memcmp(f->data,expected[i],7));
        } else EXPECT(f->indicator==-1 && !f->length);
    }
    EXPECT(q.fetch(r->stmt,h.error,1,2,0)==100);
    return 0;
}

static int rows(Reader *r,U count,const unsigned char *one,const unsigned char *two) {
    const unsigned char *expected[]={one,two,NULL};
    EXPECT(count<=ARRAYSIZE(expected));
    return check_rows(r,count,expected);
}

static int bind_date(P st,P *bind,Field *f,U pos,I bytes) {
    if (pos) return q.bypos(st,bind,h.error,pos,f->data,bytes,SQLT_DAT,
                           &f->indicator,&f->length,&f->code,0,NULL,0);
    return q.byname(st,bind,h.error,TEXT_PTR(":StAmP"),-1,f->data,bytes,SQLT_DAT,
                    &f->indicator,&f->length,&f->code,0,NULL,0);
}

// The scripted peer also runs this sequence. It expects one E only, after
// fixing the original buffer without rebinding or preparing a new plan.
static int inserts(P st,Reader *r) {
    EXPECT(!PREPARE(st,"insert into events values (:id,:stamp)"));
    P key=NULL,date=NULL;
    I id=1;
    Field in={0},unused={0};
    EXPECT(!q.bypos(st,&key,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
    EXPECT(!bind_date(st,&date,&in,2,7) && date);
    P saved=date;
    EXPECT(bind_date(st,&date,&unused,2,6)==-1 && !failure(5) && date==saved);
    EXPECT(bind_date(st,&date,&unused,0,8)==-1 && !failure(5) && date==saved);
    static const struct { H length; int16_t ind; U index; unsigned char byte; } bad[]={
        {0,0,2,2},{6,0,2,2},{8,0,2,2},{7,1,2,2},{7,-2,2,2},
        {7,0,0,99},{7,0,0,100},{7,0,0,200},{7,0,1,99},{7,0,1,200},
        {7,0,0,119}, // February 29 in a non-leap century
        {7,0,2,0},{7,0,2,13},{7,0,3,0},{7,0,3,30},
        {7,0,4,0},{7,0,4,25},{7,0,5,0},{7,0,5,61},{7,0,6,0},{7,0,6,61}
    };
    for (U i=0;i<ARRAYSIZE(bad);i++) {
        memcpy(in.data,leap,7);
        in.data[bad[i].index]=bad[i].byte;
        in.length=bad[i].length;
        in.indicator=bad[i].ind;
        EXPECT(!write_row(st,&in,5));
        if (r) EXPECT(!scan(r) && !rows(r,0,NULL,NULL));
    }
    memcpy(in.data,leap,7);
    in.length=7;
    in.indicator=0;
    EXPECT(!write_row(st,&in,0));
    if (!r) return 0;
    EXPECT(!scan(r) && !rows(r,1,leap,NULL));
    id=2;
    EXPECT(!bind_date(st,&date,&in,0,7));
    memcpy(in.data,first,7);
    EXPECT(!write_row(st,&in,0));
    // NULL takes precedence over invalid data and an invalid actual length.
    id=3;
    memset(in.data,0xff,7);
    in.indicator=-1;
    in.length=UINT16_MAX;
    EXPECT(!write_row(st,&in,0));
    EXPECT(!scan(r) && !rows(r,3,leap,first));
    return 0;
}

static int updates(P st,Reader *r) {
    Reader other={0};
    EXPECT(!reader(&other) && !scan(&other));
    Field in={0};
    memcpy(in.data,last,7);
    in.length=7;
    P date=NULL,key=NULL;
    // One name in both SET and WHERE. Only the server knows the target types.
    EXPECT(!PREPARE(st,"update events set stamp=:stamp where id=:STAMP"));
    EXPECT(!bind_date(st,&date,&in,0,7) && !write_row(st,&in,7));
    EXPECT(!scan(r) && !rows(r,3,leap,first));

    EXPECT(!PREPARE(st,"update events set stamp=:stamp where id=:id"));
    date=NULL;
    EXPECT(!bind_date(st,&date,&in,0,7));
    Field wrong=in;
    EXPECT(!bind_date(st,&key,&wrong,2,7) && !write_row(st,&in,7));
    EXPECT(!scan(r) && !rows(r,3,leap,first));
    I id=2;
    EXPECT(!q.bypos(st,&key,h.error,2,&id,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
    in.length=6;
    EXPECT(!write_row(st,&in,5) && !scan(r) && !rows(r,3,leap,first));
    in.length=7;
    EXPECT(!write_row(st,&in,0) && !scan(r) && !rows(r,3,leap,last));
    id=1;
    EXPECT(!q.bypos(st,&date,h.error,1,in.data,7,SQLT_DAT,&in.indicator,NULL,&in.code,0,NULL,0));
    memcpy(in.data,first,7);
    EXPECT(!write_row(st,&in,0) && !scan(r) && !rows(r,3,first,last));
    in.indicator=-1;
    EXPECT(!write_row(st,&in,0) && !scan(r) && !rows(r,3,NULL,last));
    EXPECT(!rows(&other,3,leap,first) && !a.drop(other.stmt,4));
    EXPECT(!PREPARE(st,"rollback") && !execute(st));
    EXPECT(!scan(r) && !rows(r,3,leap,first));
    return 0;
}

static int tables(P st,int legacy) {
    EXPECT(!PREPARE(st,"create table events(id number primary key,stamp date)") && !execute(st));
    Field f={0};
    P bind=NULL;
    if (legacy) {
        EXPECT(!PREPARE(st,"insert into events values (1,:stamp)"));
        EXPECT(bind_date(st,&bind,&f,1,7)==-1 && !failure(5) && !bind);
        EXPECT(!PREPARE(st,"update events set stamp=:stamp where id=1"));
        EXPECT(bind_date(st,&bind,&f,0,7)==-1 && !failure(5) && !bind);
    } else {
        Reader r={0};
        EXPECT(!reader(&r) && !inserts(st,&r));
        EXPECT(!PREPARE(st,"commit") && !execute(st));
        EXPECT(!updates(st,&r) && !a.drop(r.stmt,4));
        EXPECT(!PREPARE(st,"select :stamp as n from dual"));
        EXPECT(bind_date(st,&bind,&f,1,7)==-1 && !failure(5) && !bind);
        EXPECT(!PREPARE(st,"delete from events where id=:stamp"));
        EXPECT(bind_date(st,&bind,&f,0,7)==-1 && !failure(5) && !bind);
        EXPECT(!PREPARE(st,"begin dbms_output.put_line(:stamp); end;"));
        EXPECT(bind_date(st,&bind,&f,1,7)==-1 && !failure(10) && !bind);
    }
    EXPECT(!PREPARE(st,"drop table events") && !execute(st));
    return 0;
}

// ALT-132. JDBC writes the first pair, OCI writes the second pair.
static const Date jdbc_stamp={120,124,2,29,24,60,60};
static const Date oci_stamp={120,125,1,1,1,1,2};
typedef const unsigned char *State[4];
static const State A={NULL,leap,NULL,leap};
static const State B={jdbc_stamp,NULL,NULL,leap};
static const State C={jdbc_stamp,NULL,oci_stamp,NULL};

static int metadata(Reader *r) {
    static const struct { const char *name; H type,size,precision; unsigned char nullable; } columns[]={
        {"ID",SQLT_NUM,22,19,0},{"STAMP",SQLT_DAT,7,0,1}
    };
    U count=0;
    EXPECT(!s.read(r->stmt,4,&count,NULL,18,h.error) && count==ARRAYSIZE(columns));
    for (U i=0;i<count;i++) {
        P param=NULL,name=NULL;
        U bytes=0;
        H type=0,size=0,precision=UINT16_MAX;
        unsigned char scale=255,nullable=255;
        EXPECT(!q.param(r->stmt,4,h.error,&param,i+1) && param);
        EXPECT(!s.read(param,53,&name,&bytes,4,h.error) && name);
        EXPECT(bytes==strlen(columns[i].name) && !memcmp(name,columns[i].name,bytes));
        EXPECT(!s.read(param,53,&type,NULL,2,h.error) && type==columns[i].type);
        EXPECT(!s.read(param,53,&size,NULL,1,h.error) && size==columns[i].size);
        EXPECT(!s.read(param,53,&precision,NULL,5,h.error) && precision==columns[i].precision);
        EXPECT(!s.read(param,53,&scale,NULL,6,h.error) && !scale);
        EXPECT(!s.read(param,53,&nullable,NULL,7,h.error) && nullable==columns[i].nullable);
        EXPECT(!q.free_desc(param,53));
    }
    return 0;
}

static int read_state(Reader *r,const State expected) {
    EXPECT(!scan(r) && !metadata(r));
    return check_rows(r,ARRAYSIZE(A),expected);
}

static int update_pair(P st,const State target) {
    EXPECT(!PREPARE(st,"update events set stamp=:stamp where id=:id"));
    P date=NULL,key=NULL;
    Field fields[2]={0};
    for (I id=3;id<=4;id++) {
        Field *in=&fields[id-3];
        const unsigned char *stamp=target[id-1];
        if (stamp) {
            memcpy(in->data,stamp,sizeof(Date));
            in->length=sizeof(Date);
        } else in->indicator=-1;
        EXPECT(!bind_date(st,&date,in,1,sizeof(Date)));
        EXPECT(!q.bypos(st,&key,h.error,2,&id,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
        EXPECT(!write_row(st,in,0));
    }
    return 0;
}

static int sync_step(const char *marker,const char *command) {
    char line[16];
    EXPECT(puts(marker)>=0 && !fflush(stdout));
    EXPECT(fgets(line,sizeof(line),stdin) && !strcmp(line,command));
    return 0;
}

enum Mode { NORMAL, LEGACY, PEER, SNAPSHOT, VERIFY_B, WRITE, ROLLBACK, VERIFY };

static int transaction(P st,enum Mode mode) {
    Reader r={0};
    EXPECT(!reader(&r));
    switch (mode) {
        case SNAPSHOT:
            EXPECT(!read_state(&r,A));
            EXPECT(!scan(&r) && !metadata(&r));
            EXPECT(!sync_step("SNAPSHOT","READ\n"));
            EXPECT(!check_rows(&r,ARRAYSIZE(A),A));
            EXPECT(!read_state(&r,B));
            break;
        case VERIFY_B:
            EXPECT(!read_state(&r,B));
            break;
        case WRITE:
            EXPECT(!read_state(&r,B) && !update_pair(st,C) && !read_state(&r,C));
            EXPECT(!sync_step("PENDING","COMMIT\n"));
            EXPECT(!PREPARE(st,"commit") && !execute(st));
            EXPECT(!read_state(&r,C));
            break;
        case ROLLBACK:
            EXPECT(!read_state(&r,C) && !update_pair(st,B) && !read_state(&r,B));
            EXPECT(!PREPARE(st,"rollback") && !execute(st));
            EXPECT(!read_state(&r,C));
            break;
        case VERIFY:
            EXPECT(!read_state(&r,C));
            break;
        default:
            return 1;
    }
    return a.drop(r.stmt,4);
}

static int run(U width,enum Mode mode) {
    unit=width;
    memset(&h,0,sizeof(h));
    EXPECT(!a.env(&h.env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!a.alloc(h.env,&h.server,8,0,NULL) && !a.alloc(h.env,&h.error,2,0,NULL));
    EXPECT(!a.attach(h.server,h.error,TEXT_PTR("127.0.0.1:1/ALTORA_P0"),TARGET_BYTES*unit,0));
    EXPECT(!a.alloc(h.env,&h.svc,3,0,NULL) && !a.alloc(h.env,&h.session,9,0,NULL));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,TEXT_PTR("altora"),6*unit,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
    P st=NULL;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL));
    if (mode==PEER) EXPECT(!inserts(st,NULL));
    else if (mode==NORMAL || mode==LEGACY) EXPECT(!tables(st,mode==LEGACY));
    else EXPECT(!transaction(st,mode));
    EXPECT(!a.drop(st,4) && !q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0));
    return a.drop(h.env,1);
}

int wmain(int argc,wchar_t **argv) {
    static const wchar_t *const names[]={
        [LEGACY]=L"legacy",[PEER]=L"peer",[SNAPSHOT]=L"snapshot",[VERIFY_B]=L"verify-b",
        [WRITE]=L"write",[ROLLBACK]=L"rollback",[VERIFY]=L"verify"
    };
    enum Mode mode=NORMAL;
    EXPECT(argc==2 || argc==3);
    if (argc==3) {
        for (U i=1;i<ARRAYSIZE(names);i++) if (!wcscmp(argv[2],names[i])) mode=i;
        EXPECT(mode!=NORMAL);
    }
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!run(1,mode));
    if (mode==NORMAL || mode==LEGACY) EXPECT(!run(2,mode));
    EXPECT(FreeLibrary(dll));
    if (mode>=SNAPSHOT) printf("PASS OCI %ls\n",names[mode]);
    else puts("PASS SQL DATE binds x86");
    return 0;
}
