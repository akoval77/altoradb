// Replay the successful IDE prepare/execute/describe sequence (ALT-6, steps 3922-3949).
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static int scalar(SessionApi s,P target,U type,U attr,P err,U width,U expected) {
    // Verify sizep and the exact write width independently on little-endian x86.
    U size=99;
    unsigned char guard[6],want[6];
    memset(guard,0xa5,sizeof(guard));
    memset(want,0xa5,sizeof(want));
    memcpy(want+1,&expected,width);
    EXPECT(!s.read(target,type,guard+1,&size,attr,err));
    EXPECT(size==width && !memcmp(guard,want,sizeof(guard)));
    return 0;
}

static int column(SessionApi s,Sql q,P stmt,P err,U pos,const char *expected,P *param) {
    EXPECT(!q.param(stmt,4,err,param,pos));
    EXPECT(!scalar(s,*param,53,1,err,2,22));
    EXPECT(!scalar(s,*param,53,286,err,2,0));
    EXPECT(!scalar(s,*param,53,2,err,2,2));
    char *name=NULL;
    U bytes=0;
    EXPECT(!s.read(*param,53,&name,&bytes,4,err));
    EXPECT(name && bytes==strlen(expected) && !memcmp(name,expected,bytes));
    EXPECT(!scalar(s,*param,53,5,err,2,19));
    EXPECT(!scalar(s,*param,53,6,err,1,0));
    EXPECT(!scalar(s,*param,53,7,err,1,0));
    EXPECT(!scalar(s,*param,53,32,err,1,0));
    EXPECT(!scalar(s,*param,53,31,err,2,0));
    return 0;
}

// ALT-25. A ROWID descriptor is passed directly, never by address of its variable.
static int no_rowid(Api a,SessionApi s,P stmt,P rid,P err) {
    U size=99;
    I code=0;
    unsigned char msg[128];
    EXPECT(s.read(stmt,4,rid,&size,19,err)==100 && size==16);
    EXPECT(a.get(err,1,NULL,&code,msg,sizeof(msg),2)==100);
    EXPECT(s.read(stmt,4,rid,NULL,19,err)==100);
    EXPECT(a.get(err,1,NULL,&code,msg,sizeof(msg),2)==100);
    return 0;
}

static int unsupported(Api a,SessionApi s,P stmt,P rid,P err) {
    U size=99;
    I code=0;
    unsigned char msg[128];
    EXPECT(s.read(stmt,4,rid,&size,19,err)==-1 && size==99);
    EXPECT(!a.get(err,1,NULL,&code,msg,sizeof(msg),2) && code==3);
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api a;
    SessionApi s;
    Sql q;
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    LoginHandles h={0},other={0};
    EXPECT(!prepare_login(a,&h) && !prepare_login(a,&other));
    P err=h.error,stmt=NULL,rowid=NULL,params[2]={0};
    char user[]="altora";
    EXPECT(!a.attach(h.server,err,local_target,TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,err));
    EXPECT(!s.set(h.session,9,user,6,22,err) && !s.begin(h.svc,err,h.session,1,0));

    const unsigned char sql[]="select 1 as k, 17 as amount from dual union all select 2, 20 from dual order by 1";
    U rows=100,memory=4096;
    EXPECT(!q.alloc_desc(h.env,&rowid,54,0,NULL) && rowid);
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL));
    EXPECT(!q.prepare(stmt,err,sql,sizeof(sql)-1,1,0));
    EXPECT(!s.set(stmt,4,&rows,0,11,err));
    EXPECT(!s.set(stmt,4,&memory,0,13,err));
    EXPECT(!scalar(s,stmt,4,24,err,2,1));
    EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
    EXPECT(!scalar(s,stmt,4,18,err,4,2));
    EXPECT(!column(s,q,stmt,err,1,"K",&params[0]));
    EXPECT(!column(s,q,stmt,err,2,"AMOUNT",&params[1]));

    P defs[2]={0};
    I key=0,amount=0;
    EXPECT(!q.define(stmt,&defs[0],err,1,&key,4,3,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&defs[1],err,2,&amount,4,3,NULL,NULL,NULL,0));
    EXPECT(!q.fetch(stmt,err,1,2,0) && key==1 && amount==17);
    EXPECT(!no_rowid(a,s,stmt,rowid,err));
    P another=NULL,guard=NULL,foreign=NULL;
    EXPECT(!q.alloc_desc(h.env,&another,54,16,&guard) && another && guard);
    EXPECT(!q.alloc_desc(other.env,&foreign,54,0,NULL) && foreign);
    memset(guard,0xa5,16);
    U size=99;
    EXPECT(s.read(stmt,4,rowid,&size,19,other.error)==-2 && size==99);
    EXPECT(!unsupported(a,s,stmt,NULL,err));
    EXPECT(!unsupported(a,s,stmt,&rowid,err));
    EXPECT(!unsupported(a,s,stmt,params[0],err));
    EXPECT(!unsupported(a,s,stmt,foreign,err));
    EXPECT(!no_rowid(a,s,stmt,another,err));
    for (U i=0;i<16;i++) EXPECT(((unsigned char *)guard)[i]==0xa5);
    EXPECT(!q.free_desc(another,54) && !unsupported(a,s,stmt,another,err));
    EXPECT(!no_rowid(a,s,stmt,rowid,err));
    EXPECT(!scalar(s,stmt,4,197,err,4,1) && !scalar(s,stmt,4,9,err,4,1));
    EXPECT(key==1 && amount==17);
    rows=0;
    memory=UINT32_MAX;
    EXPECT(!s.set(stmt,4,&rows,sizeof(rows),11,err));
    EXPECT(!s.set(stmt,4,&memory,sizeof(memory),13,err));
    EXPECT(!q.fetch(stmt,err,1,2,0) && key==2 && amount==20);
    EXPECT(!no_rowid(a,s,stmt,rowid,err));
    EXPECT(q.fetch(stmt,err,1,2,0)==100);
    EXPECT(!unsupported(a,s,stmt,rowid,err));

    U sentinel=77;
    EXPECT(s.set(stmt,4,NULL,0,11,err)==-1);
    EXPECT(s.set(stmt,4,&rows,2,13,err)==-1);
    EXPECT(s.set(stmt,4,&rows,0,12,err)==-1);
    EXPECT(s.set(stmt,4,&rows,0,11,other.error)==-2);
    EXPECT(s.read(stmt,4,&sentinel,NULL,11,err)==-1 && sentinel==77);
    EXPECT(s.read(stmt,4,&sentinel,NULL,13,err)==-1 && sentinel==77);
    EXPECT(s.set(params[0],53,&rows,0,286,err)==-1);
    EXPECT(s.read(params[0],53,NULL,NULL,286,err)==-1);
    EXPECT(s.read(params[0],53,&sentinel,NULL,31,other.error)==-2 && sentinel==77);
    EXPECT(!s.read(params[0],53,&sentinel,NULL,31,err) && !sentinel);

    P extra=NULL,second=NULL;
    EXPECT(q.alloc_desc(stmt,&second,54,0,NULL)==-2 && !second);
    EXPECT(q.alloc_desc(h.env,&second,54,8,NULL)==-1 && !second);
    EXPECT(q.alloc_desc(h.env,&second,54,SIZE_MAX,&extra)==-1 && !second && !extra);
    EXPECT(!q.alloc_desc(other.env,&second,54,8,&extra) && second && second!=rowid && extra);
    memset(extra,1,8);
    EXPECT(a.drop(rowid,54)==-2 && q.free_desc(rowid,53)==-2);
    EXPECT(q.free_desc(params[0],54)==-2 && !q.free_desc(params[0],53));
    EXPECT(s.read(rowid,54,&sentinel,NULL,31,err)==-1 && !sentinel);
    EXPECT(s.set(rowid,54,&rows,0,11,err)==-1);
    EXPECT(!a.drop(stmt,4));
    EXPECT(s.read(params[1],53,&sentinel,NULL,32,err)==-2);
    EXPECT(!release_login(a,other) && q.free_desc(second,54)==-2);

    // Re-execute after a nonempty batch. A short Fetch2 returns 100 with one row.
    const char *queries[]={"select 1+2 as n from dual","select id from t_check",
                           "select id from t_check where id=2"};
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL));
    for (U i=0;i<ARRAYSIZE(queries);i++) {
        EXPECT(!q.prepare(stmt,err,(const unsigned char *)queries[i],strlen(queries[i]),1,0));
        EXPECT(!unsupported(a,s,stmt,rowid,err));
        I values[2]={0};
        P def=NULL;
        EXPECT(!q.define(stmt,&def,err,1,values,4,3,NULL,NULL,NULL,0));
        for (U pass=0;pass<2;pass++) {
            EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
            EXPECT(!unsupported(a,s,stmt,rowid,err));
            values[0]=0;
            int rc=pass ? q.fetch2(stmt,err,2,2,0,0) : q.fetch(stmt,err,1,2,0);
            EXPECT(rc==(pass || i==2 ? 100 : 0));
            if (i==2) EXPECT(!unsupported(a,s,stmt,rowid,err));
            else {
                EXPECT(!no_rowid(a,s,stmt,rowid,err));
                EXPECT(!unsupported(a,s,stmt,foreign,err));
                EXPECT(values[0]==(i ? 1 : 3) && !values[1]);
            }
            EXPECT(!scalar(s,stmt,4,197,err,4,i!=2) && !scalar(s,stmt,4,9,err,4,i!=2));
        }
        EXPECT(q.fetch2(stmt,err,2,2,0,0)==100 && !unsupported(a,s,stmt,rowid,err));
    }
    EXPECT(!a.drop(stmt,4));
    EXPECT(!q.free_desc(rowid,54) && q.free_desc(rowid,54)==-2);
    EXPECT(!release_login(a,h) && FreeLibrary(dll));
    puts("PASS SQL metadata");
    return 0;
}
