// Synthetic DATE predicates through the exported Win32 OCI entry points.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_CHR=1, SQLT_INT=3, SQLT_DAT=12 };
static Api a;
static SessionApi s;
static Sql q;
static LoginHandles h;
static U unit;
#define TEXT_PTR(str) (unit==2 ? (P)L##str : (P)str)
#define PREPARE(st,str) q.prepare(st,h.error,TEXT_PTR(str),(sizeof(str)-1)*unit,1,0)

typedef struct {
    unsigned char data[7];
    int16_t indicator;
    H length,code;
} Field;
static const Field before={{120,100,2,29,24,60,60},0,7,0};
static const Field midnight={{120,100,3,1,1,1,1},0,7,0};
static const Field after={{120,100,3,1,1,1,2},0,7,0};
static const Field absent={{255},-1,UINT16_MAX,0};

static int failure(I expected) {
    I code=0;
    unsigned char msg[256];
    EXPECT(!a.get(h.error,1,NULL,&code,msg,sizeof(msg),2) && code==expected);
    if (expected==7) {
        static const char mismatch[]="ALT-00007: Query failed. TYPE_MISMATCH";
        for (U i=0;i<sizeof(mismatch);i++)
            EXPECT(msg[i*unit]==mismatch[i] && (unit==1 || !msg[i*unit+1]));
    }
    return 0;
}

static int execute(P st,U iters) {
    return q.execute(h.svc,st,h.error,iters,0,NULL,NULL,0);
}

static int bind_date(P st,P *bind,Field *f,U pos,I size) {
    if (pos) return q.bypos(st,bind,h.error,pos,f->data,size,SQLT_DAT,
                           &f->indicator,&f->length,&f->code,0,NULL,0);
    return q.byname(st,bind,h.error,TEXT_PTR(":CuToFf"),-1,f->data,size,SQLT_DAT,
                    &f->indicator,&f->length,&f->code,0,NULL,0);
}

static int changed(P st,Field *f,U expected) {
    U rows=UINT32_MAX;
    f->code=42;
    EXPECT(!execute(st,1) && !f->code);
    EXPECT(!s.read(st,4,&rows,NULL,9,h.error) && rows==expected);
    return 0;
}

static int seed(P st) {
    EXPECT(!PREPARE(st,"insert into ticks values (:id,:cutoff)"));
    P key=NULL,bind=NULL;
    I id;
    Field f;
    EXPECT(!q.bypos(st,&key,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
    EXPECT(!bind_date(st,&bind,&f,2,7));
    const Field *dates[]={&before,&midnight,&midnight,&after,&absent};
    for (id=1;id<=5;id++) {
        f=*dates[id-1];
        EXPECT(!changed(st,&f,1));
    }
    EXPECT(!PREPARE(st,"commit") && !execute(st,1));
    return 0;
}

// Each expected key is one digit. Check order, duplicates and exhaustion.
static int fetch(P st,I *key,const char *ids) {
    for (;*ids;ids++) EXPECT(!q.fetch(st,h.error,1,2,0) && *key==*ids-'0');
    EXPECT(q.fetch(st,h.error,1,2,0)==100);
    return 0;
}

static int scan(P st,I *key,const char *ids) {
    EXPECT(!execute(st,0));
    return fetch(st,key,ids);
}

static int rejected(P st,U iters,H *rc,I code) {
    U rows=UINT32_MAX;
    *rc=42;
    EXPECT(execute(st,iters)==-1 && !failure(code) && *rc==42);
    EXPECT(!s.read(st,4,&rows,NULL,9,h.error) && !rows);
    if (!iters) EXPECT(q.fetch(st,h.error,1,2,0)==-1 && !failure(4));
    return 0;
}

// Check a local rejection, then two server errors and a retry on this plan.
// On return the same slot again refers to the caller's date.
static int retry(P st,P *bind,Field *f,U iters) {
    P saved=*bind;
    Field other=after;
    EXPECT(bind_date(st,bind,&other,1,6)==-1 && !failure(5) && *bind==saved);
    EXPECT(bind_date(st,bind,&other,0,8)==-1 && !failure(5) && *bind==saved);
    *f=before;
    f->length=6;
    EXPECT(!rejected(st,iters,&f->code,5));
    f->length=8;
    EXPECT(!rejected(st,iters,&f->code,5));
    *f=before;
    f->data[0]=119; // Non-leap century.
    EXPECT(!rejected(st,iters,&f->code,5));
    *f=before;
    f->data[6]=61;
    EXPECT(!rejected(st,iters,&f->code,5));
    *f=midnight;
    f->indicator=-2;
    EXPECT(!rejected(st,iters,&f->code,5));
    *f=absent;
    if (iters) EXPECT(!changed(st,f,0));
    else {
        f->code=42;
        EXPECT(!execute(st,0) && !f->code && q.fetch(st,h.error,1,2,0)==100);
    }
    I number=1;
    H length=unit,rc=0;
    EXPECT(!q.bypos(st,bind,h.error,1,&number,4,SQLT_INT,NULL,NULL,&rc,0,NULL,0));
    EXPECT(!rejected(st,iters,&rc,7));
    EXPECT(!q.bypos(st,bind,h.error,1,TEXT_PTR("x"),unit,SQLT_CHR,NULL,&length,&rc,0,NULL,0));
    EXPECT(!rejected(st,iters,&rc,7));
    *f=midnight;
    return bind_date(st,bind,f,1,7);
}

static int compare(P st,U pos,const char *ids) {
    P def=NULL,bind=NULL;
    I key=0;
    Field f=midnight;
    EXPECT(!q.define(st,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!bind_date(st,&bind,&f,pos,7));
    EXPECT(!scan(st,&key,ids));
    f=absent;
    EXPECT(!scan(st,&key,""));
    f=midnight;
    return scan(st,&key,ids);
}

static int predicates(P st) {
    EXPECT(!PREPARE(st,"select id from ticks where stamp = :cutoff order by id"));
    P def=NULL,bind=NULL;
    I key=0;
    Field f=before;
    EXPECT(!q.define(st,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!bind_date(st,&bind,&f,0,7));
    EXPECT(!scan(st,&key,"1") && !execute(st,0));
    EXPECT(!retry(st,&bind,&f,0) && !scan(st,&key,"23"));
    f=after;
    EXPECT(!scan(st,&key,"4"));
    EXPECT(!PREPARE(st,"select id from ticks where stamp <> :cutoff order by id"));
    EXPECT(!compare(st,1,"14"));
    EXPECT(!PREPARE(st,"select id from ticks where stamp < :cutoff order by id"));
    EXPECT(!compare(st,0,"1"));
    EXPECT(!PREPARE(st,"select id from ticks where stamp <= :cutoff order by id"));
    EXPECT(!compare(st,1,"123"));
    EXPECT(!PREPARE(st,"select id from ticks where stamp > :cutoff order by id"));
    EXPECT(!compare(st,0,"4"));
    EXPECT(!PREPARE(st,"select id from ticks where stamp >= :cutoff order by id"));
    return compare(st,1,"234");
}

static int changes(P st) {
    P other=NULL,def=NULL,cut=NULL,bind=NULL;
    I key=0;
    Field limit=midnight,f=absent;
    EXPECT(!a.alloc(h.env,&other,4,0,NULL));
    EXPECT(!PREPARE(other,"select id from ticks where stamp = :cutoff order by id"));
    EXPECT(!q.define(other,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!bind_date(other,&cut,&limit,1,7) && !execute(other,0));
    // One slot for the assignment and the predicate.
    EXPECT(!PREPARE(st,"update ticks set stamp=:cutoff where stamp < :CUTOFF"));
    EXPECT(!bind_date(st,&bind,&f,0,7) && !retry(st,&bind,&f,1));
    EXPECT(!changed(st,&f,1));
    EXPECT(!fetch(other,&key,"23") && !scan(other,&key,"123"));
    EXPECT(!execute(other,0));
    EXPECT(!PREPARE(st,"delete from ticks where stamp >= :cutoff"));
    bind=NULL;
    EXPECT(!bind_date(st,&bind,&f,1,7) && !retry(st,&bind,&f,1));
    EXPECT(!changed(st,&f,4));
    EXPECT(!fetch(other,&key,"123") && !scan(other,&key,""));
    EXPECT(!PREPARE(st,"select id from ticks order by id"));
    def=NULL;
    EXPECT(!q.define(st,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!scan(st,&key,"5"));
    EXPECT(!PREPARE(st,"rollback") && !execute(st,1));
    EXPECT(!scan(other,&key,"23") && !a.drop(other,4));
    EXPECT(!PREPARE(st,"select id from ticks order by id"));
    def=NULL;
    EXPECT(!q.define(st,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    return scan(st,&key,"12345");
}

static int tables(P st,int legacy) {
    EXPECT(!PREPARE(st,"create table ticks(id number primary key,stamp date)") && !execute(st,1));
    P bind=NULL;
    Field f=midnight;
    if (legacy) {
        EXPECT(PREPARE(st,"select id from ticks where stamp = :cutoff")==-1 && !failure(7));
        EXPECT(PREPARE(st,"update ticks set stamp=:cutoff where stamp < :CUTOFF")==-1 && !failure(7));
        EXPECT(PREPARE(st,"delete from ticks where stamp >= :cutoff")==-1 && !failure(7));
        EXPECT(!PREPARE(st,"select id from ticks where id = :cutoff"));
        EXPECT(bind_date(st,&bind,&f,0,7)==-1 && !failure(5) && !bind);
        EXPECT(!PREPARE(st,"delete from ticks where id = :cutoff"));
        EXPECT(bind_date(st,&bind,&f,1,7)==-1 && !failure(5) && !bind);
    } else {
        EXPECT(!seed(st) && !predicates(st) && !changes(st));
        EXPECT(!PREPARE(st,"begin dbms_output.put_line(:cutoff); end;"));
        EXPECT(bind_date(st,&bind,&f,1,7)==-1 && !failure(10) && !bind);
    }
    EXPECT(!PREPARE(st,"drop table ticks") && !execute(st,1));
    return 0;
}

static int run(U width,int legacy) {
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
    EXPECT(!a.alloc(h.env,&st,4,0,NULL) && !tables(st,legacy));
    EXPECT(!a.drop(st,4) && !q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0));
    return a.drop(h.env,1);
}

int wmain(int argc,wchar_t **argv) {
    int legacy=argc==3 && !wcscmp(argv[2],L"legacy");
    EXPECT(argc==2 || legacy);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!run(1,legacy) && !run(2,legacy));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL DATE predicates x86");
    return 0;
}
