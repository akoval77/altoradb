// ALT-15. Independent ABI regression: pass the described type and size to Define.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static int numbers(Api a,SessionApi s,Sql q,LoginHandles h,P stmt) {
    const unsigned char sql[]=
        "select 0 as n from dual union all select 5 from dual "
        "union all select -5 from dual union all select 2767 from dual "
        "union all select -2767 from dual union all select 100000 from dual "
        "union all select 1234567 from dual union all select 9223372036854775807 from dual "
        "union all select -9223372036854775808 from dual";
    P err=h.error,param=NULL,def=NULL;
    EXPECT(!q.prepare(stmt,err,sql,sizeof(sql)-1,1,0));
    EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
    EXPECT(!q.param(stmt,4,err,&param,1));
    H type=0,size=0;
    EXPECT(!s.read(param,53,&type,NULL,2,err) && type==2);
    EXPECT(!s.read(param,53,&size,NULL,1,err) && size==22);
    EXPECT(!q.free_desc(param,53));
    unsigned char out[2*22+1];
    H len[2],status[2];
    int16_t ind[2];
    int rc=q.define(stmt,&def,err,1,out,size,type,ind,len,status,0);
    if (rc) {
        I code=0;
        unsigned char msg[128];
        EXPECT(!a.get(err,1,NULL,&code,msg,sizeof(msg),2));
        fprintf(stderr,"Define SQLT_NUM (22) rc=%d ALT-%05d\n",rc,(int)code);
    }
    EXPECT(!rc && def);
    // Oracle OCI 19c, Data Types, table 5-3, plus both int64 endpoints.
    static const unsigned char vnu[][13]={
        {1,128}, {2,193,6}, {3,62,96,102}, {3,194,28,68}, {4,61,74,34,102},
        {2,195,11}, {5,196,2,24,46,68},
        {11,202,10,23,34,73,4,69,55,78,59,8},
        {12,53,92,79,68,29,98,33,47,24,43,93,102}
    };
    for (U pass=0;pass<3;pass++) {
        if (pass) {
            type=pass==1 ? 6 : 2;
            size=pass==1 ? 22 : 21;
            EXPECT(!q.define(stmt,&def,err,1,out,size,type,ind,len,status,0));
            EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
        }
        for (U start=0;start<=10;start+=2) {
            memset(out,0xab,sizeof(out));
            memset(ind,0xff,sizeof(ind));
            memset(len,0xff,sizeof(len));
            memset(status,0xff,sizeof(status));
            U count=start<8 ? 2 : start==8 ? 1 : 0;
            rc=pass ? q.fetch2(stmt,err,2,2,0,0) : q.fetch(stmt,err,2,2,0);
            EXPECT(rc==(count==2 ? 0 : 100));
            U rows=99;
            EXPECT(!s.read(stmt,4,&rows,NULL,197,err) && rows==count);
            EXPECT(!s.read(stmt,4,&rows,NULL,9,err) && rows==(start<8 ? start+2 : 9));
            unsigned char expected[sizeof(out)];
            memset(expected,0xab,sizeof(expected));
            for (U i=0;i<2;i++) {
                if (i<count) {
                    const unsigned char *v=vnu[start+i];
                    H bytes=v[0]+(type==6);
                    EXPECT(len[i]==bytes && !ind[i] && !status[i]);
                    memcpy(expected+size*i,v+(type==2),bytes);
                } else EXPECT(ind[i]==-1 && len[i]==UINT16_MAX && status[i]==UINT16_MAX);
            }
            EXPECT(!memcmp(out,expected,sizeof(out)));
        }
    }
    return 0;
}

static int conversions(Api a,SessionApi s,Sql q,LoginHandles h,P stmt) {
    const unsigned char sql[]=
        "select -9223372036854775808, :x, :x, :x, :x, :x, :x, :x from dual "
        "union all select 42, 128, 128, 128, 128, 128, 128, 128 from dual";
    P err=h.error,bind=NULL,def[8]={0};
    EXPECT(!q.prepare(stmt,err,sql,sizeof(sql)-1,1,0));
    I x=7;
    EXPECT(!q.bypos(stmt,&bind,err,1,&x,4,3,NULL,NULL,NULL,0,NULL,0));
    char text[2][21],raw[2][3];
    H len[2]={0},rawlen[2]={0};
    int16_t small[2]={0},ind[2]={-1,-1};
    uint8_t u[2]={0};
    int64_t big[2]={0};
    float single[2]={0};
    double dbl[2]={0};
    unsigned char num[2][22];
    EXPECT(!q.define(stmt,&def[0],err,1,text,21,5,ind,len,NULL,0));
    EXPECT(!q.define(stmt,&def[1],err,2,raw,3,1,NULL,rawlen,NULL,0));
    EXPECT(!q.define(stmt,&def[2],err,3,big,8,3,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&def[3],err,4,single,4,4,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&def[4],err,5,dbl,8,4,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&def[5],err,6,u,1,68,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&def[6],err,7,num,22,2,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&def[7],err,8,small,1,3,NULL,NULL,NULL,0));

    // Reject invalid redefinitions without discarding the existing definition.
    const struct {H dtype; I size;} bad[]={
        {2,20},{2,23},{6,21},{1,0},{5,1},{1,65536},{3,5},{68,-1},{4,2},{999,4}
    };
    for (U i=0;i<ARRAYSIZE(bad);i++)
        EXPECT(q.define(stmt,&def[0],err,1,text,bad[i].size,bad[i].dtype,NULL,NULL,NULL,0)==-1);

    // Check the whole batch before publishing any values, lengths or indicators.
    memset(text,0x55,sizeof(text));
    for (U pass=0;pass<3;pass++) {
        if (pass==1) {
            EXPECT(!q.define(stmt,&def[7],err,8,small,2,3,NULL,NULL,NULL,0));
            x=-3;  // negative into an unsigned destination
        }
        if (pass==2) {
            EXPECT(!q.define(stmt,&def[0],err,1,text,20,5,ind,len,NULL,0));
            x=7;  // no room for the terminator after INT64_MIN
        }
        EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
        EXPECT(q.fetch(stmt,err,2,2,0)==-1);
        I code=0;
        unsigned char message[128];
        EXPECT(!a.get(err,1,NULL,&code,message,sizeof(message),2) && code==8);
        U n=99;
        EXPECT(!s.read(stmt,4,&n,NULL,197,err) && !n);
        EXPECT(!s.read(stmt,4,&n,NULL,9,err) && !n);
        EXPECT(text[0][0]==0x55 && ind[0]==-1 && !len[0] && !big[0]);
        EXPECT(q.fetch(stmt,err,1,2,0)==-1);
    }
    EXPECT(!q.define(stmt,&def[0],err,1,text,21,5,ind,len,NULL,0));
    for (x=7;x<=8;x++) {
        EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
        memset(raw,'!',sizeof(raw));
        EXPECT(!q.fetch2(stmt,err,2,2,0,0));
        EXPECT(!strcmp(text[0],"-9223372036854775808") && !strcmp(text[1],"42"));
        EXPECT(!ind[0] && !ind[1] && len[0]==20 && len[1]==2);
        EXPECT(rawlen[0]==1 && rawlen[1]==3 && raw[0][0]=='0'+x && raw[0][1]=='!');
        EXPECT(!memcmp(raw[1],"128",3));
        EXPECT(big[0]==x && big[1]==128 && single[0]==x && single[1]==128);
        EXPECT(dbl[0]==x && dbl[1]==128 && u[0]==x && u[1]==128);
        EXPECT(num[0][0]==193 && num[0][1]==x+1 && small[0]==x && small[1]==128);
    }
    EXPECT(!q.define(stmt,&def[0],err,1,big,8,3,NULL,NULL,NULL,0));
    EXPECT(!q.define(stmt,&def[2],err,3,raw,3,1,NULL,NULL,NULL,0));
    EXPECT(!q.execute(h.svc,stmt,err,0,0,NULL,NULL,0));
    EXPECT(!q.fetch(stmt,err,2,2,0));
    EXPECT(big[0]==INT64_MIN && big[1]==42 && !memcmp(raw,"9  128",6));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    Api a;
    SessionApi s;
    Sql q;
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    LoginHandles h={0};
    P stmt=NULL;
    char user[]="altora";
    EXPECT(!prepare_login(a,&h));
    EXPECT(!a.attach(h.server,h.error,local_target,TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.session,9,user,6,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL));
    EXPECT(!numbers(a,s,q,h,stmt));
    EXPECT(!conversions(a,s,q,h,stmt));
    EXPECT(!a.drop(stmt,4));
    EXPECT(!q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0));
    EXPECT(!release_login(a,h));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL NUMBER x86");
    return 0;
}
