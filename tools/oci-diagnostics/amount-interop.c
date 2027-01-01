// Independent Win32 OCI client for the H11 decimal predicate fixture.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_NUM=2, SQLT_INT=3, SQLT_VNU=6 };
static Api api;
static SessionApi s;
static Sql q;
static LoginHandles h;
#define PREPARE(st,text) q.prepare(st,h.error,(P)(text),sizeof(text)-1,1,0)
#define EXECUTE(st,n) q.execute(h.svc,st,h.error,n,0,NULL,NULL,0)

// Fixed VNU bytes. NUM output omits the leading length byte.
typedef unsigned char Byte;
static const Byte low[]={4,62,100,77,102};       // -1.24
static const Byte middle[]={4,62,100,78,102};    // -1.23
static const Byte cent[]={2,192,2};              // 0.01
static const Byte high[]={3,193,10,100};         // 9.99
static const Byte negative[]={5,62,100,78,61,102}; // -1.234
static const Byte positive[]={2,191,91};         // 0.009

typedef struct {
    I id;
    const Byte *price;
} Row;

typedef struct {
    U count;
    Row rows[6];
    // Ordered matches for each threshold, terminated by zero.
    I above_negative[7],above_positive[7];
} State;

static const State initial={
    6,{{1,low},{2,middle},{3,middle},{4,cent},{5,NULL},{6,high}},
    {2,3,4,6},{4,6}
};
static const State updated={
    6,{{1,low},{2,middle},{3,middle},{4,middle},{5,NULL},{6,middle}},
    {2,3,4,6},{0}
};
static const State deleted={2,{{1,low},{5,NULL}},{0},{0}};
static const State pending_rollback={1,{{5,NULL}},{0},{0}};

typedef struct {
    Byte data[22];
    int16_t indicator;
    H length,code;
} Field;

typedef struct {
    P filtered,all;
    I id;
    Field input,output;
} Reader;

static int bind_number(P stmt,Field *f) {
    P bind=NULL;
    EXPECT(!q.bypos(stmt,&bind,h.error,1,f->data,sizeof(f->data),SQLT_VNU,
                    &f->indicator,&f->length,&f->code,0,NULL,0) && bind);
    return 0;
}

static void set_number(Field *f,const Byte *value) {
    f->indicator=value ? 0 : -1;
    f->length=value ? value[0]+1 : 0;
    f->code=42;
    if (value) memcpy(f->data,value,f->length);
}

static int open_reader(Reader *r) {
    P def=NULL;
    EXPECT(!api.alloc(h.env,&r->filtered,4,0,NULL));
    EXPECT(!PREPARE(r->filtered,"select id from amounts where price > :x order by id"));
    EXPECT(!bind_number(r->filtered,&r->input));
    EXPECT(!q.define(r->filtered,&def,h.error,1,&r->id,sizeof(I),SQLT_INT,NULL,NULL,NULL,0));
    def=NULL;
    EXPECT(!api.alloc(h.env,&r->all,4,0,NULL));
    EXPECT(!PREPARE(r->all,"select id, price from amounts order by id"));
    EXPECT(!q.define(r->all,&def,h.error,1,&r->id,sizeof(I),SQLT_INT,NULL,NULL,NULL,0));
    Field *f=&r->output;
    return q.define(r->all,&def,h.error,2,f->data,sizeof(f->data),SQLT_NUM,
                    &f->indicator,&f->length,&f->code,0);
}

// Reuse the statement and bind, changing only the contents of the buffer.
static int filter(Reader *r,const Byte *value) {
    set_number(&r->input,value);
    EXPECT(!EXECUTE(r->filtered,0) && !r->input.code);
    return 0;
}

static int ids(Reader *r,const I *expected) {
    for (;*expected;expected++) {
        r->id=0;
        EXPECT(!q.fetch(r->filtered,h.error,1,2,0) && r->id==*expected);
    }
    EXPECT(q.fetch(r->filtered,h.error,1,2,0)==100);
    return 0;
}

static int verify(Reader *r,const State *state) {
    static const I empty[]={0};
    EXPECT(!filter(r,negative) && !ids(r,state->above_negative));
    EXPECT(!filter(r,positive) && !ids(r,state->above_positive));
    EXPECT(!filter(r,NULL) && !ids(r,empty));
    EXPECT(!EXECUTE(r->all,0));
    P param=NULL;
    H type=0,precision=0;
    Byte scale=0;
    EXPECT(!q.param(r->all,4,h.error,&param,2) && param);
    EXPECT(!s.read(param,53,&type,NULL,2,h.error) && type==SQLT_NUM);
    EXPECT(!s.read(param,53,&precision,NULL,5,h.error) && precision==5);
    EXPECT(!s.read(param,53,&scale,NULL,6,h.error) && scale==2);
    EXPECT(!q.free_desc(param,53));
    for (U i=0;i<state->count;i++) {
        const Row *row=&state->rows[i];
        Field *f=&r->output;
        memset(f,0x55,sizeof(*f));
        r->id=0;
        EXPECT(!q.fetch(r->all,h.error,1,2,0) && r->id==row->id && !f->code);
        if (row->price) {
            EXPECT(!f->indicator && f->length==row->price[0]);
            EXPECT(!memcmp(f->data,row->price+1,f->length));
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

static int remove_rows(Reader *r,int conflict,int rollback) {
    P stmt=NULL;
    Field input={0};
    U count=UINT32_MAX;
    EXPECT(!api.alloc(h.env,&stmt,4,0,NULL));
    if (rollback) EXPECT(!PREPARE(stmt,"delete from amounts where price < :x"));
    else EXPECT(!PREPARE(stmt,"delete from amounts where price > :x"));
    EXPECT(!bind_number(stmt,&input));
    set_number(&input,conflict ? positive : negative);
    if (conflict) EXPECT(puts("ENTER")>=0 && !fflush(stdout));
    EXPECT(!EXECUTE(stmt,1) && !input.code);
    if (conflict) EXPECT(!signal_step("RETURNED","CHECK\n"));
    EXPECT(!s.read(stmt,4,&count,NULL,9,h.error));
    EXPECT(count==(conflict ? 0u : rollback ? 1u : 4u));
    EXPECT(!verify(r,conflict ? &updated : rollback ? &pending_rollback : &deleted));
    if (conflict || rollback) EXPECT(!PREPARE(stmt,"rollback"));
    else {
        EXPECT(!signal_step("PENDING","COMMIT\n"));
        EXPECT(!PREPARE(stmt,"commit"));
    }
    EXPECT(!EXECUTE(stmt,1));
    EXPECT(!verify(r,conflict ? &updated : &deleted));
    return api.drop(stmt,4);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==3);
    int snapshot=!wcscmp(argv[2],L"snapshot"),conflict=!wcscmp(argv[2],L"conflict");
    int write=!wcscmp(argv[2],L"write"),rollback=!wcscmp(argv[2],L"rollback");
    int verify_b=!wcscmp(argv[2],L"verify-b");
    EXPECT(snapshot || conflict || verify_b || write || rollback || !wcscmp(argv[2],L"verify"));
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&api) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!prepare_login(api,&h));
    EXPECT(!api.attach(h.server,h.error,local_target,TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,(P)"altora",6,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));

    Reader r={0};
    EXPECT(!open_reader(&r));
    EXPECT(!verify(&r,(snapshot || conflict) ? &initial : (verify_b || write) ? &updated : &deleted));
    if (snapshot) {
        EXPECT(!filter(&r,positive));
        EXPECT(!signal_step("SNAPSHOT","READ\n"));
        EXPECT(!ids(&r,initial.above_positive));
        EXPECT(!filter(&r,positive) && !ids(&r,updated.above_positive));
        EXPECT(!verify(&r,&updated));
    } else if (conflict || write || rollback) EXPECT(!remove_rows(&r,conflict,rollback));

    EXPECT(!api.drop(r.filtered,4) && !api.drop(r.all,4));
    EXPECT(!q.end(h.svc,h.error,h.session,0) && !s.detach(h.server,h.error,0));
    EXPECT(!release_login(api,h) && FreeLibrary(dll));
    printf("PASS OCI %ls\n",argv[2]);
    return 0;
}
