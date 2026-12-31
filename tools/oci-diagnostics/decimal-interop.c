// Two independent clients on one typed database. Fixed OCI bytes, no shared encoder.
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

// SQLT_VNU has a length prefix. The expected results have column scale 2.
static const unsigned char initial[]={3,193,8,26};       // 7.25
static const unsigned char jdbc[]={4,62,89,70,102};      // -12.31
static const unsigned char local[]={3,193,100,100};      // 99.99
static const unsigned char source[]={4,193,100,100,50};  // 99.9949
static const unsigned char too_big[]={5,194,10,100,100,51}; // 999.995
typedef const unsigned char *State[4];
static const State seeded={NULL,initial,NULL,initial};
static const State after_jdbc={jdbc,NULL,NULL,initial};
static const State after_oci={jdbc,NULL,local,NULL};

typedef struct {
    P stmt;
    I id;
    unsigned char number[22];
    int16_t indicator;
    H length,code;
} Reader;

static int open_reader(Reader *r) {
    P def=NULL;
    EXPECT(!api.alloc(h.env,&r->stmt,4,0,NULL));
    EXPECT(!PREPARE(r->stmt,"select id,amount from entries order by id"));
    EXPECT(!q.define(r->stmt,&def,h.error,1,&r->id,4,SQLT_INT,NULL,NULL,NULL,0));
    return q.define(r->stmt,&def,h.error,2,r->number,sizeof(r->number),SQLT_NUM,
                    &r->indicator,&r->length,&r->code,0);
}

static int rows(Reader *r,const State expected) {
    P param=NULL;
    H type=0,precision=0;
    unsigned char scale=0;
    EXPECT(!q.param(r->stmt,4,h.error,&param,2) && param);
    EXPECT(!s.read(param,53,&type,NULL,2,h.error) && type==SQLT_NUM);
    EXPECT(!s.read(param,53,&precision,NULL,5,h.error) && precision==5);
    EXPECT(!s.read(param,53,&scale,NULL,6,h.error) && scale==2);
    EXPECT(!q.free_desc(param,53));
    for (U i=0;i<ARRAYSIZE(seeded);i++) {
        memset(r->number,0x55,sizeof(r->number));
        r->indicator=42;
        r->length=r->code=42;
        EXPECT(!q.fetch(r->stmt,h.error,1,2,0) && r->id==(I)i+1 && r->code==0);
        const unsigned char *want=expected[i];
        if (want) {
            EXPECT(!r->indicator && r->length==want[0]);
            EXPECT(!memcmp(r->number,want+1,r->length));
        } else EXPECT(r->indicator==-1 && !r->length);
    }
    EXPECT(q.fetch(r->stmt,h.error,1,2,0)==100);
    return 0;
}

static int signal_step(const char *marker,const char *command) {
    char line[16];
    EXPECT(puts(marker)>=0 && !fflush(stdout));
    EXPECT(fgets(line,sizeof(line),stdin) && !strcmp(line,command));
    return 0;
}

static int write_pair(P st,Reader *r,int rollback) {
    P key=NULL,amount=NULL;
    I id=3;
    int16_t ind=0;
    H length=sizeof(too_big),code=42;
    unsigned char buffer[22]={0};
    EXPECT(!PREPARE(st,"update entries set amount=:amount where id=:id"));
    EXPECT(!q.bypos(st,&amount,h.error,1,buffer,sizeof(buffer),SQLT_VNU,&ind,&length,&code,0,NULL,0));
    EXPECT(!q.bypos(st,&key,h.error,2,&id,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
    memcpy(buffer,too_big,sizeof(too_big));
    EXPECT(EXECUTE(st,1)==-1);
    I error=0;
    unsigned char msg[256]={0};
    EXPECT(!api.get(h.error,1,NULL,&error,msg,sizeof(msg),2) && error==7);
    EXPECT(memchr(msg,0,sizeof(msg)) && strstr((char *)msg,"NUMERIC_OVERFLOW")!=NULL);
    EXPECT(!EXECUTE(r->stmt,0) && !rows(r,rollback ? after_oci : after_jdbc));
    for (;id<=4;id++) {
        const unsigned char *value=rollback ? after_jdbc[id-1] : (id==3 ? source : NULL);
        ind=value ? 0 : -1;
        length=value ? value[0]+1 : 0;
        if (value) memcpy(buffer,value,length);
        U count=0;
        code=42;
        EXPECT(!EXECUTE(st,1) && !code);
        EXPECT(!s.read(st,4,&count,NULL,9,h.error) && count==1);
    }
    EXPECT(!EXECUTE(r->stmt,0) && !rows(r,rollback ? after_jdbc : after_oci));
    if (rollback) EXPECT(!PREPARE(st,"rollback"));
    else {
        EXPECT(!signal_step("PENDING","COMMIT\n"));
        EXPECT(!PREPARE(st,"commit"));
    }
    EXPECT(!EXECUTE(st,1));
    EXPECT(!EXECUTE(r->stmt,0) && !rows(r,after_oci));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==3);
    int snapshot=!wcscmp(argv[2],L"snapshot"), verify_b=!wcscmp(argv[2],L"verify-b");
    int write=!wcscmp(argv[2],L"write"), rollback=!wcscmp(argv[2],L"rollback");
    EXPECT(snapshot || verify_b || write || rollback || !wcscmp(argv[2],L"verify"));
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&api) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!prepare_login(api,&h));
    EXPECT(!api.attach(h.server,h.error,(P)"127.0.0.1:1/ALTORA_P0",TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,(P)"altora",6,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
    Reader r={0};
    EXPECT(!open_reader(&r) && !EXECUTE(r.stmt,0));
    EXPECT(!rows(&r,snapshot ? seeded : (verify_b || write) ? after_jdbc : after_oci));
    if (snapshot) {
        EXPECT(!EXECUTE(r.stmt,0) && !signal_step("SNAPSHOT","READ\n"));
        EXPECT(!rows(&r,seeded));
        EXPECT(!EXECUTE(r.stmt,0) && !rows(&r,after_jdbc));
    } else if (write || rollback) {
        P st=NULL;
        EXPECT(!api.alloc(h.env,&st,4,0,NULL) && !write_pair(st,&r,rollback));
        EXPECT(!api.drop(st,4));
    }
    EXPECT(!api.drop(r.stmt,4) && !q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0) && !api.drop(h.env,1));
    EXPECT(FreeLibrary(dll));
    printf("PASS OCI %ls\n",argv[2]);
    return 0;
}
