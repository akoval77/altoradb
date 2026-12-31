// Independent Win32 OCI client for FilterJdbc's H11 fixture.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_INT=3, SQLT_DAT=12 };
static Api api;
static SessionApi s;
static Sql q;
static LoginHandles h;
#define PREPARE(st,text) q.prepare(st,h.error,(P)(text),sizeof(text)-1,1,0)
#define EXECUTE(st,n) q.execute(h.svc,st,h.error,n,0,NULL,NULL,0)

typedef unsigned char Date[7];
static const Date before={120,100,2,29,24,60,60};
static const Date midnight={120,100,3,1,1,1,1};
static const Date later={120,100,3,1,1,1,2};

typedef struct {
    I id;
    const unsigned char *stamp;
} Row;

typedef struct {
    U count;
    Row rows[6];
} State;

static const State initial={6,{{1,before},{2,before},{3,midnight},{4,midnight},{5,NULL},{6,later}}};
static const State updated={6,{{1,midnight},{2,midnight},{3,midnight},{4,midnight},{5,NULL},{6,later}}};
static const State deleted={2,{{5,NULL},{6,later}}};
static const State pending_rollback={1,{{5,NULL}}};

typedef struct {
    Date data;
    int16_t indicator;
    H length,code;
} Field;

typedef struct {
    P filtered,all;
    I id;
    Field input,output;
} Reader;

static int bind_date(P stmt,Field *f) {
    P bind=NULL;
    EXPECT(!q.bypos(stmt,&bind,h.error,1,f->data,sizeof(Date),SQLT_DAT,
                    &f->indicator,&f->length,&f->code,0,NULL,0) && bind);
    return 0;
}

// Keep one bind per statement and change only its buffer between executions.
static int run_date(P stmt,Field *f,const unsigned char *value,U iters) {
    if (value) memcpy(f->data,value,sizeof(Date));
    f->indicator=value ? 0 : -1;
    f->length=value ? sizeof(Date) : 0;
    f->code=42;
    EXPECT(!EXECUTE(stmt,iters) && !f->code);
    return 0;
}

static int open_reader(Reader *r) {
    P def=NULL;
    EXPECT(!api.alloc(h.env,&r->filtered,4,0,NULL));
    EXPECT(!PREPARE(r->filtered,"select id from events where stamp = :stamp order by id"));
    EXPECT(!bind_date(r->filtered,&r->input));
    EXPECT(!q.define(r->filtered,&def,h.error,1,&r->id,sizeof(I),SQLT_INT,NULL,NULL,NULL,0));
    def=NULL;
    EXPECT(!api.alloc(h.env,&r->all,4,0,NULL));
    EXPECT(!PREPARE(r->all,"select id, stamp from events order by id"));
    EXPECT(!q.define(r->all,&def,h.error,1,&r->id,sizeof(I),SQLT_INT,NULL,NULL,NULL,0));
    Field *f=&r->output;
    return q.define(r->all,&def,h.error,2,f->data,sizeof(Date),SQLT_DAT,
                    &f->indicator,&f->length,&f->code,0);
}

static int ids(Reader *r,const State *state,const unsigned char *value) {
    for (U i=0;i<state->count;i++) {
        const Row *row=&state->rows[i];
        if (!value || !row->stamp || memcmp(row->stamp,value,sizeof(Date))) continue;
        r->id=0;
        EXPECT(!q.fetch(r->filtered,h.error,1,2,0) && r->id==row->id);
    }
    EXPECT(q.fetch(r->filtered,h.error,1,2,0)==100);
    return 0;
}

static int verify(Reader *r,const State *state) {
    const unsigned char *filters[]={NULL,later,before,midnight,NULL};
    for (U i=0;i<ARRAYSIZE(filters);i++) {
        EXPECT(!run_date(r->filtered,&r->input,filters[i],0));
        EXPECT(!ids(r,state,filters[i]));
    }
    EXPECT(!EXECUTE(r->all,0));
    for (U i=0;i<state->count;i++) {
        const Row *row=&state->rows[i];
        Field *f=&r->output;
        memset(f,0x55,sizeof(*f));
        r->id=0;
        EXPECT(!q.fetch(r->all,h.error,1,2,0) && r->id==row->id && !f->code);
        if (row->stamp) {
            EXPECT(!f->indicator && f->length==sizeof(Date));
            EXPECT(!memcmp(f->data,row->stamp,sizeof(Date)));
        } else EXPECT(f->indicator==-1 && !f->length);
    }
    EXPECT(q.fetch(r->all,h.error,1,2,0)==100);
    return 0;
}

static int signal_step(const char *marker,const char *command) {
    char line[16];
    EXPECT(puts(marker)>=0 && !fflush(stdout));
    EXPECT(fgets(line,sizeof(line),stdin) && !strcmp(line,command));
    return 0;
}

static int remove_rows(Reader *r,int rollback) {
    P stmt=NULL;
    Field input={0};
    U count=UINT32_MAX;
    EXPECT(!api.alloc(h.env,&stmt,4,0,NULL));
    EXPECT(!PREPARE(stmt,"delete from events where stamp = :stamp"));
    EXPECT(!bind_date(stmt,&input));
    EXPECT(!run_date(stmt,&input,NULL,1));
    EXPECT(!s.read(stmt,4,&count,NULL,9,h.error) && !count);
    EXPECT(!run_date(stmt,&input,rollback ? later : midnight,1));
    EXPECT(!s.read(stmt,4,&count,NULL,9,h.error) && count==(rollback ? 1u : 4u));
    EXPECT(!verify(r,rollback ? &pending_rollback : &deleted));
    if (rollback) EXPECT(!PREPARE(stmt,"rollback"));
    else {
        EXPECT(!signal_step("PENDING","COMMIT\n"));
        EXPECT(!PREPARE(stmt,"commit"));
    }
    EXPECT(!EXECUTE(stmt,1));
    EXPECT(!verify(r,&deleted));
    return api.drop(stmt,4);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==3);
    int snapshot=!wcscmp(argv[2],L"snapshot"),verify_b=!wcscmp(argv[2],L"verify-b");
    int write=!wcscmp(argv[2],L"write"),rollback=!wcscmp(argv[2],L"rollback");
    EXPECT(snapshot || verify_b || write || rollback || !wcscmp(argv[2],L"verify"));
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&api) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!prepare_login(api,&h));
    EXPECT(!api.attach(h.server,h.error,local_target,TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,(P)"altora",6,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));

    Reader r={0};
    EXPECT(!open_reader(&r));
    EXPECT(!verify(&r,snapshot ? &initial : (verify_b || write) ? &updated : &deleted));
    if (snapshot) {
        EXPECT(!run_date(r.filtered,&r.input,before,0));
        EXPECT(!signal_step("SNAPSHOT","READ\n"));
        EXPECT(!ids(&r,&initial,before));
        EXPECT(!run_date(r.filtered,&r.input,before,0) && !ids(&r,&updated,before));
        EXPECT(!verify(&r,&updated));
    } else if (write || rollback) EXPECT(!remove_rows(&r,rollback));

    EXPECT(!api.drop(r.filtered,4) && !api.drop(r.all,4));
    EXPECT(!q.end(h.svc,h.error,h.session,0) && !s.detach(h.server,h.error,0));
    EXPECT(!release_login(api,h) && FreeLibrary(dll));
    printf("PASS OCI %ls\n",argv[2]);
    return 0;
}
