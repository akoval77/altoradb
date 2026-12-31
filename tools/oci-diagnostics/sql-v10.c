// ALT-138. Synthetic H10 NUMBER inputs through the exported Win32 OCI API.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static Api a;
static SessionApi s;
static Sql q;
static LoginHandles h;
static U unit;
#define TEXT_PTR(str) (unit==2 ? (P)L##str : (P)str)
#define PREPARE(st,str) q.prepare(st,h.error,TEXT_PTR(str),(sizeof(str)-1)*unit,1,0)

enum { SQLT_NUM=2, SQLT_VNU=6, SQLT_DAT=12 };
enum { ID, GROSS, CENTS, TENTHS, STAMP, COLS };
typedef unsigned char Byte;
typedef struct {
    Byte data[23];
    int16_t indicator;
    H length,code;
} Field;
typedef struct {
    P stmt;
    Field out[COLS];
} Reader;
typedef struct {
    const Byte *id,*gross,*cents,*tenths;
} Row;

// Fixed VNU fixtures. NUM starts at the second byte. Neither conversion
// routine from the DLL participates in constructing expected results.
static const Byte zero[]={1,128},one[]={2,193,2},two[]={2,193,3},three[]={2,193,4};
static const Byte hundred[]={2,194,2},tiny[]={2,128,2};
static const Byte x[]={4,193,2,25,91};             // 1.249
static const Byte rounded[]={3,193,2,26};          // 1.25
static const Byte direct[]={3,193,2,21};           // 1.2
static const Byte minus[]={4,62,100,76,102};       // -1.25
static const Byte away[]={4,62,100,71,102};        // -1.3
static const Byte carry[]={4,193,10,100,51};       // 9.995
static const Byte neg_carry[]={5,62,92,2,51,102};  // -9.995
static const Byte ten[]={2,193,11},neg_ten[]={3,62,91,102};
static const Byte overflow[]={5,194,10,100,100,51}; // 999.995
// 38 nines at scale 35. The twentieth group aligns the odd scale.
// A full negative mantissa must omit the terminator.
static const Byte high[]={21,194,10,100,100,100,100,100,100,100,100,100,
                                    100,100,100,100,100,100,100,100,100,91};
static const Byte low[]={21,61,92,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,2,11};
_Static_assert(sizeof(high)==22 && sizeof(low)==22,"full VNU width");
static Byte stamp[]={120,100,2,29,13,35,57};
static const Row initial[]={
    {one,high,rounded,direct},{two,low,minus,away},
    {three,zero,NULL,NULL},{hundred,zero,hundred,hundred}
};

static int ascii(const Byte *data,const char *text,U bytes) {
    if (bytes!=strlen(text)*unit) return 0;
    for (U i=0;i<bytes;i+=unit)
        if (data[i]!=text[i/unit] || (unit==2 && data[i+1])) return 0;
    return 1;
}

static int failure(I expected,const char *message) {
    Byte msg[256];
    I code=0;
    EXPECT(!a.get(h.error,1,NULL,&code,msg,sizeof(msg),2) && code==expected);
    if (message) {
        U n=strlen(message)*unit;
        EXPECT(n+unit<=sizeof(msg) && ascii(msg,message,n));
        EXPECT(!msg[n] && (unit==1 || !msg[n+1]));
    }
    return 0;
}

static int execute(P st) {
    return q.execute(h.svc,st,h.error,1,0,NULL,NULL,0);
}

enum Outcome { ACCEPT, BAD_INPUT, OVERFLOW_ERROR, REQUIRED };
static int write_row(P st,Field *f,enum Outcome result) {
    U rows=UINT32_MAX;
    f->code=42;
    if (result==ACCEPT) EXPECT(!execute(st) && !f->code);
    else {
        EXPECT(execute(st)==-1 && f->code==42);
        if (result==BAD_INPUT) EXPECT(!failure(5,NULL));
        else EXPECT(!failure(7,result==REQUIRED ? "ALT-00007: Query failed. NOT_NULL" :
                            "ALT-00007: Query failed. NUMERIC_OVERFLOW"));
    }
    EXPECT(!s.read(st,4,&rows,NULL,9,h.error) && rows==(result==ACCEPT ? 1u : 0u));
    return 0;
}

static int metadata(P st) {
    static const struct { const char *name; H precision; Byte scale,nullable; } cols[COLS]={
        {"ID",19,0,0},{"GROSS",38,35,0},{"CENTS",5,2,1},{"TENTHS",4,1,1},{"STAMP",0,0,1}
    };
    U count=0;
    EXPECT(!s.read(st,4,&count,NULL,18,h.error) && count==COLS);
    for (U i=0;i<count;i++) {
        P param=NULL,name=NULL;
        U bytes=0;
        H type=0,size=0,precision=UINT16_MAX;
        Byte scale=255,nullable=255;
        EXPECT(!q.param(st,4,h.error,&param,i+1) && param);
        EXPECT(!s.read(param,53,&name,&bytes,4,h.error) && name && ascii(name,cols[i].name,bytes));
        EXPECT(!s.read(param,53,&type,NULL,2,h.error) && type==(i==STAMP ? SQLT_DAT : SQLT_NUM));
        EXPECT(!s.read(param,53,&size,NULL,1,h.error) && size==(i==STAMP ? 7 : 22));
        EXPECT(!s.read(param,53,&precision,NULL,5,h.error) && precision==cols[i].precision);
        EXPECT(!s.read(param,53,&scale,NULL,6,h.error) && scale==cols[i].scale);
        EXPECT(!s.read(param,53,&nullable,NULL,7,h.error) && nullable==cols[i].nullable);
        EXPECT(!q.free_desc(param,53));
    }
    return 0;
}

static const H types[COLS]={SQLT_NUM,SQLT_VNU,SQLT_NUM,SQLT_VNU,SQLT_DAT};

static int reader(Reader *r,int by_key) {
    EXPECT(!a.alloc(h.env,&r->stmt,4,0,NULL));
    if (by_key) EXPECT(!PREPARE(r->stmt,"select id,gross,cents,tenths,stamp from num_inputs where id=:val"));
    else EXPECT(!PREPARE(r->stmt,"select id,gross,cents,tenths,stamp from num_inputs order by id"));
    EXPECT(!metadata(r->stmt));
    for (U i=0;i<COLS;i++) {
        Field *f=&r->out[i];
        P def=NULL;
        EXPECT(!q.define(r->stmt,&def,h.error,i+1,f->data,i==STAMP ? 7 : 22,types[i],
                         &f->indicator,&f->length,&f->code,0) && def);
    }
    return 0;
}

static int scan(Reader *r) {
    return q.execute(h.svc,r->stmt,h.error,0,0,NULL,NULL,0);
}

static int check_rows(Reader *r,U count,const Row *expected) {
    for (U i=0;i<count;i++) {
        const Row *row=expected+i;
        const Byte *values[]={row->id,row->gross,row->cents,row->tenths};
        memset(r->out,0x55,sizeof(r->out));
        EXPECT(!q.fetch(r->stmt,h.error,1,2,0));
        for (U j=0;j<STAMP;j++) {
            const Byte *v=values[j];
            Field *f=&r->out[j];
            EXPECT(!f->code && f->indicator==(v ? 0 : -1));
            if (!v) EXPECT(!f->length && f->data[0]==0x55);
            else {
                H prefix=types[j]==SQLT_VNU;
                EXPECT(f->length==v[0]+prefix && !memcmp(f->data,v+1-prefix,f->length));
                EXPECT(f->data[f->length]==0x55);
            }
        }
        Field *d=&r->out[STAMP];
        EXPECT(!d->indicator && !d->code && d->length==7 && !memcmp(d->data,stamp,7));
    }
    EXPECT(q.fetch(r->stmt,h.error,1,2,0)==100);
    return 0;
}

static int rows(Reader *r,U count,const Row *expected) {
    EXPECT(!scan(r));
    return check_rows(r,count,expected);
}

static void set(Field *f,H type,const Byte *v) {
    memset(f->data,0xff,sizeof(f->data));
    f->indicator=v ? 0 : -1;
    f->length=v ? v[0]+(type==SQLT_VNU) : UINT16_MAX;
    if (v) memcpy(f->data,v+(type==SQLT_NUM),f->length);
}

static int bind_number(P st,P *bind,Field *f,H type,U pos,I cap,int length) {
    H *n=length ? &f->length : NULL;
    if (pos) return q.bypos(st,bind,h.error,pos,f->data,cap,type,&f->indicator,n,&f->code,0,NULL,0);
    return q.byname(st,bind,h.error,TEXT_PTR(":VaL"),-1,f->data,cap,type,
                    &f->indicator,n,&f->code,0,NULL,0);
}

// Reuse one live binding. Rejected registrations must preserve both its
// handle and the existing buffer, and malformed inputs must never reach DML.
static int malformed(P st,P *bind,Field *f,H type) {
    static const Byte bad[][8]={
        {0},{1,127},{1,129},{2,193,0},{2,193,101},{3,193,1,2},{3,193,2,1},
        {2,62,102},{2,62,100},{3,62,100,99},{4,62,100,102,102},
        {4,62,101,100,102},{4,62,100,101,102},{3,62,1,102}
    };
    Field other={0};
    U pos=type==SQLT_NUM ? 0 : 3;
    I min=type==SQLT_NUM ? 1 : 2;
    EXPECT(!bind_number(st,bind,f,type,pos,23,1) && *bind);
    P saved=*bind;
    EXPECT(bind_number(st,bind,&other,type,pos,min-1,1)==-1 && !failure(5,NULL) && *bind==saved);
    EXPECT(bind_number(st,bind,&other,type,pos,65536,1)==-1 && !failure(5,NULL) && *bind==saved);
    if (type==SQLT_NUM)
        EXPECT(bind_number(st,bind,&other,type,pos,22,0)==-1 && !failure(5,NULL) && *bind==saved);
    for (U i=0;i<ARRAYSIZE(bad);i++) {
        set(f,type,bad[i]);
        EXPECT(!write_row(st,f,BAD_INPUT));
    }
    set(f,type,one);
    f->length=0;
    EXPECT(!write_row(st,f,BAD_INPUT));
    f->length=UINT16_MAX;
    EXPECT(!write_row(st,f,BAD_INPUT));
    set(f,type,one);
    f->indicator=-2;
    EXPECT(!write_row(st,f,BAD_INPUT));
    f->indicator=1;
    EXPECT(!write_row(st,f,BAD_INPUT));
    set(f,type,high);
    f->data[f->length-1]=100; // 39 significant digits
    EXPECT(!write_row(st,f,BAD_INPUT));
    set(f,type,low);
    f->data[f->length++]=102;
    if (type==SQLT_VNU) f->data[0]++;
    EXPECT(!write_row(st,f,BAD_INPUT));
    if (type==SQLT_VNU) {
        set(f,type,one);
        f->length--;
        EXPECT(!write_row(st,f,BAD_INPUT));
        f->length+=2;
        EXPECT(!write_row(st,f,BAD_INPUT));
        f->data[0]=255;
        EXPECT(!write_row(st,f,BAD_INPUT));
    }
    return 0;
}

static int inserts(P st,Reader *r) {
    EXPECT(!PREPARE(st,"insert into num_inputs values (:id,:gross,:val,:VAL,:stamp)"));
    P key=NULL,exact=NULL,value=NULL,date=NULL;
    Field id={0},gross={0},val={0};
    set(&id,SQLT_NUM,one);
    set(&gross,SQLT_VNU,high);
    EXPECT(!bind_number(st,&key,&id,SQLT_NUM,1,2,1));
    EXPECT(!bind_number(st,&exact,&gross,SQLT_VNU,2,22,0));
    EXPECT(!q.bypos(st,&date,h.error,4,stamp,sizeof(stamp),SQLT_DAT,NULL,NULL,NULL,0,NULL,0));
    EXPECT(!malformed(st,&value,&val,SQLT_NUM) && !rows(r,0,initial));
    set(&val,SQLT_NUM,x);
    EXPECT(!write_row(st,&val,ACCEPT) && !rows(r,1,initial));

    set(&id,SQLT_NUM,two);
    set(&gross,SQLT_VNU,low);
    EXPECT(!malformed(st,&value,&val,SQLT_VNU) && !rows(r,1,initial));
    set(&val,SQLT_VNU,overflow);
    EXPECT(!write_row(st,&val,OVERFLOW_ERROR) && !rows(r,1,initial));
    set(&val,SQLT_VNU,minus);
    set(&gross,SQLT_VNU,NULL);
    EXPECT(!write_row(st,&gross,REQUIRED) && !rows(r,1,initial));
    set(&gross,SQLT_VNU,low);
    EXPECT(!write_row(st,&val,ACCEPT) && !rows(r,2,initial));

    // NULL overrides both a bad length and an invalid VNU prefix.
    set(&id,SQLT_NUM,three);
    set(&gross,SQLT_VNU,tiny);
    set(&val,SQLT_VNU,NULL);
    EXPECT(!write_row(st,&val,ACCEPT) && !rows(r,3,initial));
    set(&id,SQLT_NUM,hundred);
    set(&gross,SQLT_VNU,zero);
    set(&val,SQLT_VNU,hundred);
    EXPECT(!write_row(st,&val,ACCEPT));
    return rows(r,ARRAYSIZE(initial),initial);
}

static int updates(P st,Reader *r) {
    Reader other={0};
    Row expected[ARRAYSIZE(initial)];
    memcpy(expected,initial,sizeof(expected));
    EXPECT(!reader(&other,0) && !scan(&other));
    EXPECT(!PREPARE(st,"update num_inputs set cents=:val where id=:id"));
    P value=NULL,key=NULL;
    Field val={0},id={0};
    set(&id,SQLT_VNU,one);
    set(&val,SQLT_NUM,carry);
    EXPECT(!bind_number(st,&key,&id,SQLT_VNU,2,3,0));
    EXPECT(!bind_number(st,&value,&val,SQLT_NUM,1,21,1));
    EXPECT(!write_row(st,&val,ACCEPT));
    expected[0].cents=ten;
    EXPECT(!rows(r,ARRAYSIZE(expected),expected));

    set(&id,SQLT_VNU,two);
    set(&val,SQLT_NUM,overflow);
    EXPECT(!write_row(st,&val,OVERFLOW_ERROR) && !rows(r,ARRAYSIZE(expected),expected));
    set(&val,SQLT_NUM,neg_carry);
    EXPECT(!write_row(st,&val,ACCEPT));
    expected[1].cents=neg_ten;
    EXPECT(!rows(r,ARRAYSIZE(expected),expected));
    set(&val,SQLT_NUM,NULL);
    EXPECT(!write_row(st,&val,ACCEPT));
    expected[1].cents=NULL;
    EXPECT(!rows(r,ARRAYSIZE(expected),expected));

    // Even a correct body must fit the registered capacity. A VNU without
    // external length must enforce this from its prefix alone.
    set(&id,SQLT_VNU,three);
    for (U i=0;i<2;i++) {
        H type=i ? SQLT_VNU : SQLT_NUM;
        EXPECT(!bind_number(st,&value,&val,type,0,i+1,!i));
        set(&val,type,one);
        EXPECT(!write_row(st,&val,BAD_INPUT) && !rows(r,ARRAYSIZE(expected),expected));
        set(&val,type,zero);
        EXPECT(!write_row(st,&val,ACCEPT));
        expected[2].cents=zero;
        EXPECT(!rows(r,ARRAYSIZE(expected),expected));
    }

    // A single name is rounded for SET but must be an exact integer for WHERE.
    EXPECT(!PREPARE(st,"update num_inputs set cents=:val where id=:VAL"));
    value=NULL;
    EXPECT(!bind_number(st,&value,&val,SQLT_VNU,0,22,1));
    set(&val,SQLT_VNU,x);
    EXPECT(!write_row(st,&val,OVERFLOW_ERROR) && !rows(r,ARRAYSIZE(expected),expected));
    set(&val,SQLT_VNU,two);
    EXPECT(!write_row(st,&val,ACCEPT));
    expected[1].cents=two;
    EXPECT(!rows(r,ARRAYSIZE(expected),expected));
    EXPECT(!check_rows(&other,ARRAYSIZE(initial),initial) && !a.drop(other.stmt,4));
    EXPECT(!PREPARE(st,"rollback") && !execute(st));
    return rows(r,ARRAYSIZE(initial),initial);
}

static int select_key(void) {
    // The first positive value outside i64, still a legal NUMBER.
    static const Byte too_big[]={11,202,10,23,34,73,4,69,55,78,59,9};
    Reader r={0};
    Field f={0};
    P bind=NULL;
    EXPECT(!reader(&r,1));
    EXPECT(!bind_number(r.stmt,&bind,&f,SQLT_NUM,0,21,1));
    set(&f,SQLT_NUM,two);
    EXPECT(!scan(&r));
    set(&f,SQLT_NUM,x);
    EXPECT(scan(&r)==-1 && !failure(7,"ALT-00007: Query failed. NUMERIC_OVERFLOW"));
    EXPECT(q.fetch(r.stmt,h.error,1,2,0)==-1 && !failure(4,NULL));
    set(&f,SQLT_NUM,too_big);
    EXPECT(scan(&r)==-1 && !failure(7,"ALT-00007: Query failed. NUMERIC_OVERFLOW"));
    set(&f,SQLT_NUM,hundred);
    EXPECT(!rows(&r,1,initial+3));
    return a.drop(r.stmt,4);
}

static int boundaries(P st,Reader *r) {
    static Byte data[UINT16_MAX];
    P bind=NULL;
    H length=0;
    EXPECT(!PREPARE(st,"delete from num_inputs where id=:val"));
    for (U i=0;i<2;i++) {
        H type=i ? SQLT_VNU : SQLT_NUM;
        EXPECT(!q.bypos(st,&bind,h.error,1,data,sizeof(data),type,NULL,&length,NULL,0,NULL,0));
        length=minus[0]+i;
        memcpy(data,minus+1-i,length);
        EXPECT(execute(st)==-1 && !failure(7,"ALT-00007: Query failed. NUMERIC_OVERFLOW"));
        EXPECT(!rows(r,ARRAYSIZE(initial),initial));
        length=hundred[0]+i;
        memcpy(data,hundred+1-i,length);
        EXPECT(!execute(st) && !rows(r,3,initial));
        P tx=NULL;
        EXPECT(!a.alloc(h.env,&tx,4,0,NULL));
        EXPECT(!PREPARE(tx,"rollback") && !execute(tx) && !a.drop(tx,4));
        EXPECT(!rows(r,ARRAYSIZE(initial),initial));
    }
    return 0;
}

static int rejected(P st,I code) {
    P bind=NULL;
    Field f={0};
    set(&f,SQLT_NUM,one);
    EXPECT(bind_number(st,&bind,&f,SQLT_NUM,1,21,1)==-1 && !failure(code,NULL) && !bind);
    set(&f,SQLT_VNU,one);
    EXPECT(bind_number(st,&bind,&f,SQLT_VNU,0,22,1)==-1 && !failure(code,NULL) && !bind);
    return 0;
}

static int tables(P st,int legacy) {
    EXPECT(!PREPARE(st,"create table num_inputs(id number primary key,gross number(38,35) not null,"
                       "cents number(5,2),tenths number(4,1),stamp date)") && !execute(st));
    if (legacy) {
        EXPECT(!PREPARE(st,"insert into num_inputs values (1,:val,null,null,null)") && !rejected(st,5));
        EXPECT(!PREPARE(st,"update num_inputs set cents=:val where id=1") && !rejected(st,5));
    } else {
        Reader r={0};
        EXPECT(!reader(&r,0) && !inserts(st,&r));
        EXPECT(!PREPARE(st,"commit") && !execute(st));
        EXPECT(!updates(st,&r) && !select_key() && !boundaries(st,&r) && !a.drop(r.stmt,4));
        EXPECT(!PREPARE(st,"begin dbms_output.put_line(:val); end;") && !rejected(st,10));
    }
    EXPECT(!PREPARE(st,"drop table num_inputs") && !execute(st));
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
    puts("PASS SQL decimal binds x86");
    return 0;
}
