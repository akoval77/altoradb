// Exercise the exported Win32 ABI with an opt-in loopback test server.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

#define WTEXT(x) ((const unsigned char *)(x)),(sizeof(x)-sizeof(WCHAR))
#define EXECUTE(svc) q.execute((svc),stmt,err,0,0,NULL,NULL,0)
#define DESCRIBE(svc) q.execute((svc),stmt,err,0,0,NULL,NULL,16)

static int descriptors(HMODULE dll,Api a,SessionApi s,Sql q) {
    int (__cdecl *alloc)(const void *,void **,uint32_t,size_t,void **);
    FARPROC f=GetProcAddress(dll,"OCIDescriptorAlloc");
    EXPECT(f);
    memcpy(&alloc,&f,sizeof(f));
    LoginHandles h={0};
    EXPECT(!prepare_login(a,&h));
    void *p=NULL,*extra=NULL;
    int32_t code=0;
    unsigned char message[128];
    EXPECT(alloc(h.env,&p,50,0,NULL)==-1 && !p);
    EXPECT(!a.get(h.env,1,NULL,&code,message,sizeof(message),1) && code==3);
    EXPECT(!alloc(h.env,&p,53,8,&extra) && p && extra);
    memset(extra,1,8);
    EXPECT(a.get(h.env,1,NULL,&code,message,sizeof(message),1)==100);
    EXPECT(s.read(p,53,&extra,NULL,4,h.error)==-1);
    EXPECT(a.drop(p,53)==-2 && q.free_desc(p,50)==-2);
    EXPECT(!q.free_desc(p,53) && q.free_desc(p,53)==-2);
    EXPECT(!release_login(a,h));
    return 0;
}

static int statements(Api a,SessionApi s,Sql q) {
    void *env=NULL,*err=NULL,*srv=NULL,*svc=NULL,*usr=NULL,*stmt=NULL;
    void *svc2=NULL,*usr2=NULL;
    LoginHandles other={0};
    EXPECT(!prepare_login(a,&other));
    EXPECT(!a.env(&env,0x4000,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!a.alloc(env,&err,2,0,NULL) && !a.alloc(env,&srv,8,0,NULL));
    EXPECT(!a.alloc(env,&svc,3,0,NULL) && !a.alloc(env,&usr,9,0,NULL));
    EXPECT(!a.alloc(env,&svc2,3,0,NULL) && !a.alloc(env,&usr2,9,0,NULL));
    EXPECT(!a.alloc(env,&stmt,4,0,NULL));
    const WCHAR target[]=L"127.0.0.1:1/ALTORA_P0";
    const WCHAR sql[]=L"select :x + 1 as result from dual union all select 0 from dual order by 1";
    WCHAR user[]=L"AlToRa",wrong[]=L"Nobody";
    EXPECT(!a.attach(srv,err,WTEXT(target),0));
    EXPECT(!s.set(svc,3,srv,0,6,err));
    EXPECT(s.set(usr,9,wrong,12,22,err)==-1);
    EXPECT(s.begin(svc,err,usr,1,0)==-1);
    EXPECT(q.prepare(stmt,err,WTEXT(sql),1,0)==-1);
    EXPECT(!s.set(usr,9,user,12,22,err) && !s.begin(svc,err,usr,1,0));
    EXPECT(q.prepare(stmt,other.error,WTEXT(sql),1,0)==-2);
    EXPECT(q.prepare(stmt,err,(const unsigned char *)sql,sizeof(sql)-1,1,0)==-1);
    EXPECT(!q.prepare(stmt,err,WTEXT(sql),1,0));
    EXPECT(DESCRIBE(other.svc)==-2);
    EXPECT(!DESCRIBE(svc) && !DESCRIBE(svc)); // No bind or define yet.
    EXPECT(EXECUTE(other.svc)==-2 && EXECUTE(svc)==-1);
    EXPECT(!s.set(svc2,3,srv,0,6,err));
    EXPECT(!s.set(usr2,9,user,12,22,err) && !s.begin(svc2,err,usr2,1,0));

    void *param=NULL,*bind=NULL,*def=NULL;
    uint32_t size=0,count=0;
    uint16_t precision=0;
    WCHAR *name=NULL;
    EXPECT(!s.read(stmt,4,&count,NULL,190,err) && count==1);
    EXPECT(q.param(stmt,4,err,&param,2)==-1 && !param);
    EXPECT(!q.param(stmt,4,err,&param,1));
    EXPECT(s.read(param,53,&name,&size,4,other.error)==-2);
    EXPECT(!s.read(param,53,&name,&size,4,err) && size==12 && !memcmp(name,L"RESULT",12));
    EXPECT(!s.read(param,53,&precision,&size,5,err) && precision==19 && size==2);

    int32_t x=INT32_MAX,values[3]={-1,-2,-3};
    int16_t indicator=-1;
    uint16_t length=4;
    EXPECT(q.bypos(stmt,&bind,err,1,&x,4,2,NULL,NULL,NULL,0,NULL,0)==-1 && !bind);
    EXPECT(!q.byname(stmt,&bind,err,WTEXT(L":X"),&x,4,3,&indicator,&length,NULL,0,NULL,0));
    EXPECT(DESCRIBE(svc2)==-1 && !DESCRIBE(svc)); // Ignore the invalid indicator.
    EXPECT(EXECUTE(svc)==-1);
    indicator=0;
    EXPECT(EXECUTE(svc2)==-1);
    EXPECT(!EXECUTE(svc));
    EXPECT(q.fetch2(stmt,err,2,2,0,0)==-1);
    EXPECT(q.define(stmt,&def,err,1,values,7,3,NULL,NULL,NULL,0)==-1 && !def);
    EXPECT(!q.define(stmt,&def,err,1,values,4,3,NULL,NULL,NULL,0));
    EXPECT(q.fetch(stmt,err,1025,2,0)==-1);
    EXPECT(q.fetch2(stmt,err,2,2,1,0)==-1);
    EXPECT(q.fetch(stmt,err,2,2,0)==-1 && values[0]==-1 && values[1]==-2);
    int32_t code=0;
    WCHAR message[128];
    EXPECT(!a.get(err,1,NULL,&code,(unsigned char *)message,sizeof(message),2) && code==8);
    EXPECT(!wcsncmp(message,L"ALT-00008",9));
    EXPECT(!s.read(stmt,4,&count,NULL,197,err) && !count);
    EXPECT(a.get(err,1,NULL,&code,(unsigned char *)message,sizeof(message),2)==100);
    x=9;
    EXPECT(!EXECUTE(svc) && !q.fetch(stmt,err,1,2,0) && values[0]==0);
    EXPECT(!s.read(stmt,4,&count,NULL,9,err) && count==1);
    EXPECT(!s.read(stmt,4,&count,NULL,197,err) && count==1);
    EXPECT(!DESCRIBE(svc));
    EXPECT(!s.read(stmt,4,&count,NULL,9,err) && !count);
    EXPECT(!s.read(stmt,4,&count,NULL,197,err) && !count);
    EXPECT(q.fetch2(stmt,err,1,2,0,0)==-1 && values[0]==0);
    EXPECT(!a.get(err,1,NULL,&code,(unsigned char *)message,sizeof(message),2) && code==4);
    x=10;
    EXPECT(!EXECUTE(svc));
    EXPECT(!q.fetch(stmt,err,2,2,0) && values[0]==0 && values[1]==11 && values[2]==-3);
    EXPECT(q.fetch2(stmt,err,1,2,0,0)==100);
    EXPECT(!s.read(stmt,4,&count,NULL,9,err) && count==2);
    EXPECT(!s.read(stmt,4,&count,NULL,197,err) && !count);

    // UTF-16 strides and returned lengths are in bytes. STR includes space
    // for a terminator, CHR uses every code unit for the value.
    WCHAR text[2][4];
    H lengths[2];
    EXPECT(q.define(stmt,&def,err,1,text,7,5,NULL,lengths,NULL,0)==-1);
    EXPECT(q.define(stmt,&def,err,1,text,2,5,NULL,lengths,NULL,0)==-1);
    EXPECT(!q.define(stmt,&def,err,1,text,8,5,NULL,lengths,NULL,0));
    x=-13;
    EXPECT(!EXECUTE(svc) && !q.fetch(stmt,err,2,2,0));
    EXPECT(lengths[0]==6 && lengths[1]==2);
    EXPECT(!memcmp(text[0],L"-12",8) && !memcmp(text[1],L"0",4));
    EXPECT(!q.define(stmt,&def,err,1,text,6,1,NULL,lengths,NULL,0));
    memset(text,0x55,sizeof(text));
    EXPECT(!EXECUTE(svc) && !q.fetch(stmt,err,2,2,0));
    EXPECT(lengths[0]==6 && lengths[1]==2);
    EXPECT(!memcmp(text,L"-120",8) && text[1][0]==0x5555);

    // End a different login first, then invalidate the exact owner. A new
    // login cannot inherit this statement, even when it reuses the handles.
    EXPECT(!q.end(svc2,err,usr2,0) && !EXECUTE(svc));
    EXPECT(!q.end(svc,err,usr,0));
    EXPECT(q.free_desc(param,53)==-2 && q.fetch(stmt,err,1,2,0)==-1);
    EXPECT(!s.begin(svc,err,usr,1,0) && EXECUTE(svc)==-1);
    EXPECT(DESCRIBE(svc)==-1);
    EXPECT(!q.prepare(stmt,err,WTEXT(sql),1,0));
    EXPECT(!q.param(stmt,4,err,&param,1));
    EXPECT(q.prepare(stmt,err,WTEXT(sql),1,1)==-1);
    EXPECT(q.free_desc(param,53)==-2 && EXECUTE(svc)==-1);
    EXPECT(DESCRIBE(svc)==-1);
    EXPECT(!q.prepare(stmt,err,WTEXT(sql),1,0));
    EXPECT(!q.param(stmt,4,err,&param,1));
    EXPECT(!a.drop(srv,8) && q.free_desc(param,53)==-2);
    EXPECT(!a.drop(env,1) && !release_login(a,other));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api a;
    SessionApi s;
    Sql q;
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!descriptors(dll,a,s,q));
    EXPECT(!statements(a,s,q));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL boundaries, UTF-16, descriptors, ownership, overflow and cleanup");
    return 0;
}
