// ALT-58. Only the public Win32 ABI is visible to this caller.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

// A single DLL instance serves both environments. Count every prepare,
// including successful calls and calls rejected before reaching the server.
static U attempts;

static int prepare(Sql q,P stmt,P err,U unit,const char *sql,U mode) {
    WCHAR wide[128];
    U n=strlen(sql);
    EXPECT(n<=ARRAYSIZE(wide));
    for (U i=0;i<n;i++) wide[i]=(unsigned char)sql[i];
    const unsigned char *input=unit==2 ? (const unsigned char *)wide : (const unsigned char *)sql;
    ++attempts;
    return q.prepare(stmt,err,input,n*unit,1,mode);
}

static int message(Api a,P err,U unit,I expected_code,const char *text) {
    unsigned char buf[256],expected[sizeof(buf)];
    U bytes=(strlen(text)+1)*unit;
    EXPECT(bytes<sizeof(buf));
    memset(expected,0x55,sizeof(expected));
    memset(expected,0,bytes);
    for (U i=0;i<bytes-unit;i+=unit) expected[i]=(unsigned char)text[i/unit];
    memset(buf,0x55,sizeof(buf));
    I code=0;
    EXPECT(!a.get(err,1,NULL,&code,buf,bytes,2) && code==expected_code);
    EXPECT(!memcmp(buf,expected,sizeof(buf)));
    return 0;
}

static int marker(Api a,P err,U unit,U id) {
    char text[128];
    int n=snprintf(text,sizeof(text),"ALT-00007: Query failed. SYNTAX [stmt=%u]",(unsigned)id);
    EXPECT(n>0 && (U)n<sizeof(text));
    return message(a,err,unit,7,text);
}

static int run(Api a,SessionApi s,Sql q,U unit) {
    LoginHandles h={0};
    EXPECT(!a.env(&h.env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!a.alloc(h.env,&h.svc,3,0,NULL) && !a.alloc(h.env,&h.server,8,0,NULL));
    EXPECT(!a.alloc(h.env,&h.session,9,0,NULL));
    EXPECT(!a.alloc(h.env,&h.error,2,0,NULL) && !a.alloc(h.env,&h.second,2,0,NULL));
    EXPECT(h.error && h.second && h.error!=h.second);
    P first=NULL,second=NULL;
    EXPECT(!a.alloc(h.env,&first,4,0,NULL) && !a.alloc(h.env,&second,4,0,NULL));
    EXPECT(first && second && first!=second);
    const unsigned char *target=unit==2 ? (const unsigned char *)L"127.0.0.1:1/ALTORA_P0" : local_target;
    WCHAR wide[]=L"altora";
    char narrow[]="altora";
    EXPECT(!a.attach(h.server,h.error,target,TARGET_BYTES*unit,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,unit==2 ? (P)wide : (P)narrow,6*unit,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));

    EXPECT(prepare(q,first,h.error,unit,"select )",0)==-1);
    U first_id=attempts;
    EXPECT(prepare(q,second,h.second,unit,"select unknown_field from dual",0)==-1);
    EXPECT(!marker(a,h.error,unit,first_id));
    EXPECT(!message(a,h.second,unit,7,"ALT-00007: Query failed. UNKNOWN_NAME"));

    // Only space for the error prefix and a complete terminator. The failed
    // read and the missing second record must leave record one available.
    unsigned char small[24];
    memset(small,0x55,sizeof(small));
    I code=0;
    EXPECT(a.get(h.error,1,NULL,&code,small,10*unit,2)==-1 && code==7);
    for (U i=0;i<10;i++) {
        EXPECT(small[i*unit]=="ALT-00007"[i]);
        if (unit==2) EXPECT(!small[i*unit+1]);
    }
    EXPECT(small[10*unit]==0x55);
    EXPECT(a.get(h.error,2,NULL,NULL,NULL,0,2)==100);
    EXPECT(!marker(a,h.error,unit,first_id));

    // Reusing a statement with a different error handle must not rewrite
    // diagnostics previously recorded on the original handle.
    EXPECT(prepare(q,first,h.second,unit,"select 1 from other",0)==-1);
    EXPECT(!message(a,h.second,unit,7,"ALT-00007: Query failed. EXPECTED_DUAL"));
    EXPECT(!marker(a,h.error,unit,first_id));
    EXPECT(prepare(q,second,h.error,unit,"select 1 from dual",1)==-1);
    EXPECT(!message(a,h.error,unit,3,"ALT-00003: Unsupported OCI operation or argument."));
    EXPECT(!prepare(q,first,h.second,unit,"select 1 from dual",0));
    EXPECT(a.get(h.second,1,NULL,NULL,NULL,0,2)==100);
    EXPECT(!q.execute(h.svc,first,h.second,0,0,NULL,NULL,0));
    EXPECT(a.get(h.second,1,NULL,NULL,NULL,0,2)==100);
    EXPECT(prepare(q,first,h.second,unit,"select )",0)==-1);
    EXPECT(!marker(a,h.second,unit,attempts));
    EXPECT(!message(a,h.error,unit,3,"ALT-00003: Unsupported OCI operation or argument."));

    // Execution errors retain their original message even after a marked
    // prepare failure on the same error handle.
    EXPECT(!prepare(q,first,h.second,unit,"select 10 / 0 from dual",0));
    EXPECT(!q.execute(h.svc,first,h.second,0,0,NULL,NULL,16));
    EXPECT(a.get(h.second,1,NULL,NULL,NULL,0,2)==100);
    EXPECT(q.execute(h.svc,first,h.second,0,0,NULL,NULL,0)==-1);
    EXPECT(!message(a,h.second,unit,7,"ALT-00007: Query failed. DIVISION_BY_ZERO"));

    EXPECT(!a.drop(first,4) && !a.drop(second,4));
    EXPECT(!q.end(h.svc,h.error,h.session,0) && !s.detach(h.server,h.error,0));
    return release_login(a,h);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api a;
    SessionApi s;
    Sql q;
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!run(a,s,q,1) && !run(a,s,q,2));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL marker x86");
    return 0;
}
