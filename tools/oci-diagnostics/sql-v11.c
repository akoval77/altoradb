// Synthetic DATE and NUMBER predicates through the exported Win32 OCI entry points.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_CHR=1, SQLT_NUM=2, SQLT_INT=3, SQLT_VNU=6, SQLT_DAT=12 };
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

// Independent fixtures in VNU format. NUM omits the length byte.
static const unsigned char negative[]={4,62,100,76,102},zero[]={1,128};
static const unsigned char exact[]={3,193,2,26},below[]={4,193,2,25,91};
static const unsigned char above[]={4,193,2,26,11},large[]={2,195,2};

static void load_number(Field *f,H type,const unsigned char *value) {
    *f=absent;
    if (!value) return;
    f->indicator=0;
    f->length=value[0]+(type==SQLT_VNU);
    memcpy(f->data,value+(type==SQLT_NUM),f->length);
}

static int bind_number(P st,P *bind,Field *f,H type,U pos) {
    if (pos) return q.bypos(st,bind,h.error,pos,f->data,sizeof(f->data),type,
                           &f->indicator,&f->length,&f->code,0,NULL,0);
    return q.byname(st,bind,h.error,TEXT_PTR(":CuToFf"),-1,f->data,sizeof(f->data),type,
                    &f->indicator,&f->length,&f->code,0,NULL,0);
}

// Invalid local inputs leave the bind usable without an E request.
static int bad_number(P st,Field *f,H type,U iters) {
    load_number(f,type,below);
    f->length=0;
    EXPECT(!rejected(st,iters,&f->code,5));
    load_number(f,type,negative);
    f->data[f->length-1]=99;
    EXPECT(!rejected(st,iters,&f->code,5));
    load_number(f,type,exact);
    f->indicator=-2;
    EXPECT(!rejected(st,iters,&f->code,5));
    load_number(f,type,NULL);
    if (iters) return changed(st,f,0);
    EXPECT(!execute(st,0) && q.fetch(st,h.error,1,2,0)==100);
    return 0;
}

static int retry_number(P st,P *bind,Field *f,H type,U pos,U iters) {
    EXPECT(!bad_number(st,f,type,iters));
    H length=unit,rc=0;
    EXPECT(!q.bypos(st,bind,h.error,1,TEXT_PTR("x"),unit,SQLT_CHR,NULL,&length,&rc,0,NULL,0));
    EXPECT(!rejected(st,iters,&rc,7));
    return bind_number(st,bind,f,type,pos);
}

static int number_scan(P st,H type,U pos,const char *ids,const char *fractional) {
    P bind=NULL,def=NULL;
    Field f;
    I key=0;
    EXPECT(!q.define(st,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!bind_number(st,&bind,&f,type,pos));
    load_number(&f,type,exact);
    EXPECT(!scan(st,&key,ids));
    EXPECT(!retry_number(st,&bind,&f,type,pos,0));
    load_number(&f,type,below);
    EXPECT(!scan(st,&key,fractional));
    load_number(&f,type,exact);
    return scan(st,&key,ids);
}

static int number_changes(P st,H type,U pos) {
    P other=NULL,def=NULL,cut=NULL,bind=NULL;
    I key=0;
    Field limit,f;
    EXPECT(!a.alloc(h.env,&other,4,0,NULL));
    EXPECT(!PREPARE(other,"select id from measures where qty = :cutoff order by id"));
    EXPECT(!q.define(other,&def,h.error,1,&key,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!bind_number(other,&cut,&limit,type,pos));
    load_number(&limit,type,exact);
    EXPECT(!execute(other,0));
    // 1.251 rounds to 1.25 for the assignment only. Both equal keys match.
    EXPECT(!PREPARE(st,"update measures set qty = :cutoff where qty < :cutoff"));
    EXPECT(!bind_number(st,&bind,&f,type,pos) && !retry_number(st,&bind,&f,type,pos,1));
    load_number(&f,type,above);
    EXPECT(!changed(st,&f,4));
    EXPECT(!fetch(other,&key,"34") && !scan(other,&key,"1234"));
    load_number(&f,type,negative);
    EXPECT(!changed(st,&f,0));
    EXPECT(!PREPARE(st,"rollback") && !execute(st,1));
    EXPECT(!scan(other,&key,"34"));
    EXPECT(!PREPARE(st,"delete from measures where qty >= :cutoff"));
    bind=NULL;
    EXPECT(!bind_number(st,&bind,&f,type,pos) && !retry_number(st,&bind,&f,type,pos,1));
    load_number(&f,type,below);
    EXPECT(!changed(st,&f,2) && !scan(other,&key,""));
    load_number(&f,type,zero);
    EXPECT(!changed(st,&f,1));
    EXPECT(!PREPARE(st,"rollback") && !execute(st,1));
    EXPECT(!scan(other,&key,"34"));
    load_number(&limit,type,negative);
    EXPECT(!scan(other,&key,"1"));
    return a.drop(other,4);
}

static int number_tables(P st,int enabled) {
    EXPECT(!PREPARE(st,"create table measures (id number primary key, qty number(5,2))") && !execute(st,1));
    if (!enabled) {
        EXPECT(PREPARE(st,"select id from measures where qty = :cutoff")==-1 && !failure(7));
        EXPECT(PREPARE(st,"update measures set qty = :cutoff where qty < :cutoff")==-1 && !failure(7));
        EXPECT(PREPARE(st,"delete from measures where qty >= :cutoff")==-1 && !failure(7));
    } else {
        P key=NULL,bind=NULL;
        I id;
        Field f;
        const unsigned char *values[]={negative,zero,exact,exact,NULL};
        EXPECT(!PREPARE(st,"insert into measures values (:id,:cutoff)"));
        EXPECT(!q.bypos(st,&key,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
        EXPECT(!bind_number(st,&bind,&f,SQLT_VNU,2));
        for (id=1;id<=5;id++) {
            load_number(&f,SQLT_VNU,values[id-1]);
            EXPECT(!changed(st,&f,1));
        }
        EXPECT(!PREPARE(st,"commit") && !execute(st,1));
        const H types[]={SQLT_NUM,SQLT_VNU};
        for (U i=0;i<ARRAYSIZE(types);i++) for (U pos=0;pos<=1;pos++) {
            EXPECT(!PREPARE(st,"select id from measures where qty = :cutoff order by id"));
            EXPECT(!number_scan(st,types[i],pos,"34",""));
            EXPECT(!number_changes(st,types[i],pos));
        }
        EXPECT(!PREPARE(st,"select id from measures where qty <> :cutoff order by id"));
        EXPECT(!number_scan(st,SQLT_NUM,1,"12","1234"));
        EXPECT(!PREPARE(st,"select id from measures where qty < :cutoff order by id"));
        EXPECT(!number_scan(st,SQLT_VNU,0,"12","12"));
        EXPECT(!PREPARE(st,"select id from measures where qty <= :cutoff order by id"));
        EXPECT(!number_scan(st,SQLT_NUM,0,"1234","12"));
        EXPECT(!PREPARE(st,"select id from measures where qty > :cutoff order by id"));
        EXPECT(!number_scan(st,SQLT_VNU,1,"","34"));
        EXPECT(!PREPARE(st,"select id from measures where qty >= :cutoff order by id"));
        EXPECT(!number_scan(st,SQLT_NUM,1,"34","34"));
        P def=NULL;
        bind=NULL;
        EXPECT(!q.define(st,&def,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0));
        EXPECT(!bind_number(st,&bind,&f,SQLT_VNU,1));
        load_number(&f,SQLT_VNU,large);
        EXPECT(!scan(st,&id,""));
        I threshold=0;
        EXPECT(!q.bypos(st,&bind,h.error,1,&threshold,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
        EXPECT(!scan(st,&id,"234"));
    }
    EXPECT(!PREPARE(st,"drop table measures") && !execute(st,1));
    return 0;
}

static int number_peer(P st) {
    P bind=NULL;
    Field f;
    EXPECT(!PREPARE(st,"delete from measures where qty >= :cutoff"));
    EXPECT(!bind_number(st,&bind,&f,SQLT_NUM,0) && !bad_number(st,&f,SQLT_NUM,1));
    load_number(&f,SQLT_NUM,below);
    EXPECT(!changed(st,&f,2));
    EXPECT(!bind_number(st,&bind,&f,SQLT_VNU,1) && !bad_number(st,&f,SQLT_VNU,1));
    load_number(&f,SQLT_VNU,negative);
    return changed(st,&f,4);
}

static int invalid_profiles(void) {
    const WCHAR *bad[]={L"",L"00",L"0512",L" 512",L"512 ",L"0x400",L"+512",L"-1",L"1",L"2048",L"15360"};
    const WCHAR *old[]={NULL,L"6",L"7",L"8",L"9",L"10"};
    P env=NULL;
    for (U i=0;i<ARRAYSIZE(bad);i++) {
        EXPECT(SetEnvironmentVariableW(L"ALTORA_OCI_EXTENSIONS",bad[i]));
        EXPECT(a.env(&env,3,NULL,NULL,NULL,NULL,0,NULL)==-1 && !env);
    }
    EXPECT(SetEnvironmentVariableW(L"ALTORA_OCI_EXTENSIONS",L"0"));
    for (U i=0;i<ARRAYSIZE(old);i++) {
        EXPECT(SetEnvironmentVariableW(L"ALTORA_OCI_PROTOCOL",old[i]));
        EXPECT(a.env(&env,3,NULL,NULL,NULL,NULL,0,NULL)==-1 && !env);
    }
    return 0;
}

enum { DATES=1, NUMBERS=2, PEER=4 };
static int run(U width,int mode) {
    unit=width;
    memset(&h,0,sizeof(h));
    EXPECT(!a.env(&h.env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    if (mode==PEER) EXPECT(SetEnvironmentVariableW(L"ALTORA_OCI_EXTENSIONS",L"0"));
    EXPECT(!a.alloc(h.env,&h.server,8,0,NULL) && !a.alloc(h.env,&h.error,2,0,NULL));
    EXPECT(!a.attach(h.server,h.error,TEXT_PTR("127.0.0.1:1/ALTORA_P0"),TARGET_BYTES*unit,0));
    EXPECT(!a.alloc(h.env,&h.svc,3,0,NULL) && !a.alloc(h.env,&h.session,9,0,NULL));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,TEXT_PTR("altora"),6*unit,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
    P st=NULL;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL));
    if (mode==PEER) EXPECT(!number_peer(st));
    else EXPECT(!tables(st,!(mode&DATES)) && !number_tables(st,mode&NUMBERS));
    EXPECT(!a.drop(st,4) && !q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0));
    return a.drop(h.env,1);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2 || argc==3);
    int mode=DATES;
    if (argc==3) {
        if (!wcscmp(argv[2],L"legacy")) mode=0;
        else if (!wcscmp(argv[2],L"numbers")) mode=NUMBERS;
        else if (!wcscmp(argv[2],L"both")) mode=DATES|NUMBERS;
        else if (!wcscmp(argv[2],L"peer")) mode=PEER;
        else EXPECT(0);
    }
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!run(1,mode));
    if (mode==PEER) EXPECT(!invalid_profiles());
    else EXPECT(!run(2,mode));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL DATE and NUMBER predicates x86");
    return 0;
}
