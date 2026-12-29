// ALT-18. SQL Window can reuse one OCIDefine* variable across columns.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_FLT=4, CAPACITY=100 };

static int fetch_rows(SessionApi s,Sql q,P stmt,P err,double *key,double *amount,U count,I delta) {
    U batch=count==5 ? 2 : CAPACITY;
    for (U total=0;;) {
        for (U i=0;i<batch;i++) key[i]=amount[i]=-1;
        U expected=count-total<batch ? count-total : batch;
        EXPECT(q.fetch(stmt,err,batch,2,0)==(expected==batch ? 0 : 100));
        U rows=99;
        EXPECT(!s.read(stmt,4,&rows,NULL,197,err) && rows==expected);
        EXPECT(!s.read(stmt,4,&rows,NULL,9,err) && rows==total+expected);
        for (U i=0;i<expected;i++) {
            I k=(I)++total;
            EXPECT(key[i]==k && amount[i]==k*10+(k==1 ? delta : 0));
        }
        for (U i=expected;i<batch;i++) EXPECT(key[i]==-1 && amount[i]==-1);
        if (!expected) return 0;
    }
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==5);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api a;
    SessionApi s;
    Sql q;
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    FILE *file=_wfopen(argv[2],L"rb");
    EXPECT(file);
    static unsigned char sql[65537];
    size_t bytes=fread(sql,1,sizeof(sql),file);
    EXPECT(bytes && bytes<sizeof(sql) && !ferror(file));
    fclose(file);
    U count=_wtoi(argv[3]);
    I delta=_wtoi(argv[4]);
    EXPECT((count==5 || count==201) && (delta==7 || delta==-3));

    LoginHandles h={0};
    EXPECT(!prepare_login(a,&h));
    P err=h.error,stmt=NULL,other=NULL;
    char user[]="altora";
    EXPECT(!a.attach(h.server,err,local_target,TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,err));
    EXPECT(!s.set(h.session,9,user,6,22,err) && !s.begin(h.svc,err,h.session,1,0));
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL) && !a.alloc(h.env,&other,4,0,NULL));
    EXPECT(!q.prepare(stmt,err,sql,bytes,1,0));

    P def=NULL,first=NULL,second=NULL;
    double key[2][CAPACITY],amount[2][CAPACITY];
    for (U pass=0;pass<2;pass++) {
        EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
        EXPECT(!q.define(stmt,&def,err,1,key[pass],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0));
        EXPECT(def && (!pass || def==first));
        first=def;
        EXPECT(!q.define(stmt,&def,err,2,amount[pass],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0));
        EXPECT(def && def!=first && (!pass || def==second));
        second=def;
        EXPECT(!fetch_rows(s,q,stmt,err,key[pass],amount[pass],count,delta));
    }

    // A valid define from a different statement must not be adopted.
    EXPECT(!q.prepare(other,err,sql,bytes,1,0));
    EXPECT(q.define(other,&def,err,1,key[0],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0)==-2);
    EXPECT(def==second);
    // Preparing the original statement again expires both defines.
    EXPECT(!q.prepare(stmt,err,sql,bytes,1,0));
    EXPECT(q.define(stmt,&def,err,1,key[0],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0)==-2);
    EXPECT(def==second);
    // Even after allocating replacement defines, neither old value may revive.
    P fresh=NULL;
    EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
    EXPECT(!q.define(stmt,&fresh,err,1,key[0],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&fresh,err,2,amount[0],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0));
    EXPECT(q.define(stmt,&first,err,2,amount[1],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0)==-2);
    EXPECT(q.define(stmt,&second,err,1,key[1],sizeof(double),SQLT_FLT,NULL,NULL,NULL,0)==-2);
    EXPECT(!fetch_rows(s,q,stmt,err,key[0],amount[0],count,delta));

    EXPECT(!a.drop(other,4) && !a.drop(stmt,4));
    EXPECT(!q.end(h.svc,err,h.session,0) && !s.detach(h.server,err,0));
    EXPECT(!release_login(a,h) && FreeLibrary(dll));
    puts("PASS SQL define x86");
    return 0;
}
