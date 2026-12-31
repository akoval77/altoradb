// ALT-24. Independent caller of the exported Win32 OCI entry points.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_CHR=1, SQLT_INT=3, SQLT_STR=5, ROWS=3 };
typedef struct {
    SessionApi s;
    Sql q;
    P svc,stmt,err;
    U unit;
} Test;

static int prepare(Test t,const WCHAR *sql) {
    if (t.unit==2)
        return t.q.prepare(t.stmt,t.err,(const unsigned char *)sql,2*wcslen(sql),1,0);
    char cp1251[512];
    BOOL replaced=FALSE;
    int n=WideCharToMultiByte(1251,WC_NO_BEST_FIT_CHARS,sql,-1,cp1251,sizeof(cp1251),NULL,&replaced);
    EXPECT(n>1 && !replaced);
    return t.q.prepare(t.stmt,t.err,(const unsigned char *)cp1251,n-1,1,0);
}

// Metadata names and catalog values are ASCII in both caller profiles.
static int ascii(Test t,const unsigned char *data,U bytes,const char *expected) {
    EXPECT(data && bytes==strlen(expected)*t.unit);
    for (U i=0;i<bytes;i+=t.unit) {
        EXPECT(data[i]==(unsigned char)*expected++);
        if (t.unit==2) EXPECT(!data[i+1]);
    }
    return 0;
}

static int describe(Test t,U pos,const char *expected,U utf8_width) {
    P param=NULL;
    EXPECT(!t.q.param(t.stmt,4,t.err,&param,pos));
    const unsigned char *name=NULL;
    U bytes=0;
    EXPECT(!t.s.read(param,53,&name,&bytes,4,t.err));
    EXPECT(!ascii(t,name,bytes,expected));
    const struct { U attr,width,value; } attrs[]={
        {2,2,SQLT_CHR}, {1,2,utf8_width*t.unit}, {286,2,utf8_width},
        {7,1,1}, {32,1,1}, {31,2,t.unit==2 ? 1000u : 171u}
    };
    for (U i=0;i<ARRAYSIZE(attrs);i++) {
        U value=0;
        EXPECT(!t.s.read(param,53,&value,&bytes,attrs[i].attr,t.err));
        EXPECT(bytes==attrs[i].width && value==attrs[i].value);
    }
    return t.q.free_desc(param,53);
}

static int row_counts(Test t,U fetched,U total) {
    U n=UINT32_MAX;
    EXPECT(!t.s.read(t.stmt,4,&n,NULL,197,t.err) && n==fetched);
    EXPECT(!t.s.read(t.stmt,4,&n,NULL,9,t.err) && n==total);
    return 0;
}

static int catalog(Test t) {
    const struct { const WCHAR *sql; const char *name,*value; } cases[]={
        {L"select * from v$version","BANNER","AltoraDB Database 0.15.0"},
        {L"select banner as product from v$version","PRODUCT","AltoraDB Database 0.15.0"},
        {L"select user from dual","USER","ALTORA"},
        {L"select user login from sys.dual","LOGIN","ALTORA"}
    };
    for (U i=0;i<ARRAYSIZE(cases);i++) {
        EXPECT(!prepare(t,cases[i].sql));
        // ALT-59. The IDE describes V$VERSION before it opens a cursor.
        EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,16));
        EXPECT(!row_counts(t,0,0));
        U count=0;
        EXPECT(!t.s.read(t.stmt,4,&count,NULL,18,t.err) && count==1);
        EXPECT(!describe(t,1,cases[i].name,strlen(cases[i].value)));
        EXPECT(t.q.fetch(t.stmt,t.err,1,2,0)==-1);
        EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0));
        U columns=0;
        EXPECT(!t.s.read(t.stmt,4,&columns,NULL,18,t.err) && columns==1);
        U width=strlen(cases[i].value);
        EXPECT(!describe(t,1,cases[i].name,width));
        P def=NULL;
        unsigned char text[64];
        memset(text,0x55,sizeof(text));
        H len=0;
        EXPECT(!t.q.define(t.stmt,&def,t.err,1,text,width*t.unit,SQLT_CHR,NULL,&len,NULL,0));
        EXPECT(!t.q.fetch(t.stmt,t.err,1,2,0));
        EXPECT(!ascii(t,text,len,cases[i].value) && text[len]==0x55);
        EXPECT(t.q.fetch2(t.stmt,t.err,1,2,0,0)==100 && !row_counts(t,0,1));
    }
    return 0;
}

static int mixed(Test t) {
    static const WCHAR query[]=
        L"select 1 as id, 'O''Brien' as label from sys.dual "
        L"union all select 2, 'Ёжик № 7 — Москва' from dual "
        L"union all select 3, '' from dual";
    // Explicit independent reference bytes, irrespective of the host code page.
    static const unsigned char cp1251[]="\xa8\xe6\xe8\xea \xb9 7 \x97 \xcc\xee\xf1\xea\xe2\xe0";
    static const WCHAR utf16[]=L"Ёжик № 7 — Москва";
    const unsigned char *sample=t.unit==2 ? (const unsigned char *)utf16 : cp1251;
    U bytes=(sizeof(cp1251)-1)*t.unit;
    enum { WIDTH=sizeof(u8"Ёжик № 7 — Москва")-1 };
    EXPECT(!prepare(t,query));
    EXPECT(!describe(t,2,"LABEL",WIDTH));
    struct {
        I ids[ROWS];
        unsigned char text[ROWS*WIDTH*2+1];
        int16_t ind[ROWS];
        H len[ROWS],status[ROWS];
    } batch;
    memset(&batch,0x55,sizeof(batch));
    P id=NULL,def=NULL;
    EXPECT(!t.q.define(t.stmt,&id,t.err,1,batch.ids,4,SQLT_INT,NULL,NULL,NULL,0));
    I invalid[ROWS]={0};
    EXPECT(t.q.define(t.stmt,&def,t.err,2,invalid,4,SQLT_INT,NULL,NULL,NULL,0)==-1 && !def);

    // The second row fits without a terminator. Failure must leave both columns
    // and all output arrays untouched, including the first, shorter row.
    unsigned char before[sizeof(batch)];
    memcpy(before,&batch,sizeof(batch));
    EXPECT(!t.q.define(t.stmt,&def,t.err,2,batch.text,bytes,SQLT_STR,batch.ind,batch.len,batch.status,0));
    EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0));
    EXPECT(t.q.fetch(t.stmt,t.err,ROWS,2,0)==-1);
    EXPECT(!memcmp(&batch,before,sizeof(batch)) && !row_counts(t,0,0));

    for (U pass=0;pass<2;pass++) {
        H type=pass ? SQLT_STR : SQLT_CHR;
        U stride=pass ? bytes+t.unit : WIDTH*t.unit;
        memset(&batch,0x55,sizeof(batch));
        EXPECT(!t.q.define(t.stmt,&def,t.err,2,batch.text,stride,type,batch.ind,batch.len,batch.status,0));
        EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0));
        EXPECT(!t.q.fetch2(t.stmt,t.err,ROWS,2,0,0) && !row_counts(t,ROWS,ROWS));
        for (U i=0;i<ROWS;i++) EXPECT(batch.ids[i]==(I)i+1 && !batch.status[i]);
        EXPECT(!batch.ind[0] && !batch.ind[1] && batch.ind[2]==-1 && !batch.len[2]);
        EXPECT(!ascii(t,batch.text,batch.len[0],"O'Brien"));
        EXPECT(batch.len[1]==bytes && !memcmp(batch.text+stride,sample,bytes));
        for (U i=0;i<2;i++) {
            const unsigned char *end=batch.text+i*stride+batch.len[i];
            for (U j=0;j<t.unit;j++) EXPECT(end[j]==(type==SQLT_STR ? 0 : 0x55));
        }
        EXPECT(batch.text[ROWS*stride]==0x55);
        memcpy(before,&batch,sizeof(batch));
        EXPECT(t.q.fetch(t.stmt,t.err,ROWS,2,0)==100 && !row_counts(t,0,ROWS));
        EXPECT(t.q.fetch2(t.stmt,t.err,1,2,0,0)==100 && !row_counts(t,0,ROWS));
        EXPECT(!memcmp(before,&batch,sizeof(batch)));
    }
    // Without rlenp, SQLT_CHR must blank-pad every element, including NULL.
    U stride=WIDTH*t.unit;
    memset(&batch,0x55,sizeof(batch));
    EXPECT(!t.q.define(t.stmt,&def,t.err,2,batch.text,stride,SQLT_CHR,batch.ind,NULL,batch.status,0));
    EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0));
    EXPECT(!t.q.fetch(t.stmt,t.err,ROWS,2,0));
    EXPECT(!batch.ind[0] && !batch.ind[1] && batch.ind[2]==-1);
    EXPECT(!ascii(t,batch.text,7*t.unit,"O'Brien"));
    EXPECT(!memcmp(batch.text+stride,sample,bytes));
    U used[ROWS]={7*t.unit,bytes,0};
    for (U i=0;i<ROWS;i++) {
        EXPECT(!batch.status[i]);
        for (U j=used[i];j<stride;j++)
            EXPECT(batch.text[i*stride+j]==(j%t.unit ? 0 : ' '));
    }
    EXPECT(batch.text[ROWS*stride]==0x55);
    return 0;
}

// Same four columns as ALT-7-window.sql. Reuse one Define and read a final
// short batch, matching the observed SQL Window call sequence.
static int demo(Test t) {
    static const WCHAR sql[]=L"select banner, user as login, 'Ёжик № 7 — Москва' as label, 7 as k from v$version";
    EXPECT(!prepare(t,sql));
    EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0));
    U cols=0;
    EXPECT(!t.s.read(t.stmt,4,&cols,NULL,18,t.err) && cols==4);
    EXPECT(!describe(t,1,"BANNER",24) && !describe(t,2,"LOGIN",6));
    EXPECT(!describe(t,3,"LABEL",sizeof(u8"Ёжик № 7 — Москва")-1));
    P def=NULL;
    unsigned char data[3][2][80]={0};
    H lengths[3][2]={0};
    for (U c=0;c<3;c++) {
        EXPECT(!t.q.define(t.stmt,&def,t.err,c+1,data[c],80,SQLT_STR,NULL,lengths[c],NULL,0));
    }
    double k[2]={0};
    EXPECT(!t.q.define(t.stmt,&def,t.err,4,k,8,4,NULL,NULL,NULL,0));
    EXPECT(t.q.fetch2(t.stmt,t.err,2,2,0,0)==100 && !row_counts(t,1,1));
    EXPECT(!ascii(t,data[0][0],lengths[0][0],"AltoraDB Database 0.15.0"));
    EXPECT(!ascii(t,data[1][0],lengths[1][0],"ALTORA") && k[0]==7 && !k[1]);
    WCHAR decoded[40]={0};
    if (t.unit==2) memcpy(decoded,data[2][0],lengths[2][0]);
    else EXPECT(MultiByteToWideChar(1251,MB_ERR_INVALID_CHARS,(char *)data[2][0],lengths[2][0],decoded,39)>0);
    EXPECT(!wcscmp(decoded,L"Ёжик № 7 — Москва"));
    return 0;
}

// The same SELECT exercises scalar text and integer inputs on a live session.
// Eight Cyrillic letters take 8 or 16 client bytes, always 16 bytes on the wire.
static int bound_select(Api a,P env,Test t,H type) {
    static const unsigned char cp[]="\xa8\xe6\xe8\xea\xa8\xe6\xe8\xea";
    static const WCHAR wide[]=L"ЁжикЁжик";
    const void *sample=t.unit==2 ? (const void *)wide : (const void *)cp;
    const void *name=t.unit==2 ? (const void *)L":p" : (const void *)":p";
    const void *key=t.unit==2 ? (const void *)L":k" : (const void *)":k";
    unsigned char buf[24]={0},out[32];
    U bytes=8*t.unit;
    H len=(H)bytes,received;
    int16_t ind=0,flag;
    I k=5,sum=0;
    P p=NULL,n=NULL,str=NULL,num=NULL;
    EXPECT(!prepare(t,L"select cast(:p as varchar2(16)) as v, :k+2 as n from dual"));
    memcpy(buf,sample,bytes);
    if (type==SQLT_CHR) {
        EXPECT(!t.q.byname(t.stmt,&p,t.err,name,-1,buf,sizeof(buf),type,&ind,&len,NULL,0,NULL,0));
        EXPECT(!t.q.bypos(t.stmt,&n,t.err,2,&k,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
    } else {
        EXPECT(!t.q.bypos(t.stmt,&p,t.err,1,buf,sizeof(buf),type,&ind,&len,NULL,0,NULL,0));
        EXPECT(!t.q.byname(t.stmt,&n,t.err,key,2*t.unit,&k,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0));
    }
    EXPECT(!t.q.define(t.stmt,&str,t.err,1,out,sizeof(out),SQLT_CHR,&flag,&received,NULL,0));
    EXPECT(!t.q.define(t.stmt,&num,t.err,2,&sum,4,SQLT_INT,NULL,NULL,NULL,0));

    Test neighbor=t;
    EXPECT(!a.alloc(env,&neighbor.stmt,4,0,NULL));
    EXPECT(!prepare(neighbor,L"select 23 as v from dual"));
    I value=0;
    P def=NULL;
    EXPECT(!t.q.define(neighbor.stmt,&def,t.err,1,&value,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!t.q.execute(t.svc,neighbor.stmt,t.err,0,0,NULL,NULL,0));
    for (int pass=0;pass<7;pass++) {
        ++k;
        memset(buf,0,sizeof(buf));
        memcpy(buf,sample,bytes);
        ind=0;
        len=(H)bytes;
        if (pass==1) { // The ninth character is ASCII: 17 UTF-8 bytes.
            buf[bytes]='x';
            len+=t.unit;
        } else if (pass==2) {
            len=sizeof(buf)+1;
            EXPECT(!t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,16));
        } else if (pass==3) {
            buf[0]=t.unit==2 ? 0 : 0x98;
            if (t.unit==2) buf[1]=0xd8;
        } else if (pass==4) {
            ind=-1;
            len=UINT16_MAX;
        } else if (pass==5) {
            len=0;
            memset(buf,0,t.unit);
        }
        I rc=t.q.execute(t.svc,t.stmt,t.err,0,0,NULL,NULL,0);
        if (pass>=1 && pass<=3) {
            I code=0;
            unsigned char msg[256]={0};
            EXPECT(rc==-1 && !a.get(t.err,1,NULL,&code,msg,sizeof(msg),2));
            EXPECT(code==(pass==2 ? 5 : 7));
            if (pass!=2) {
                const char *reason=pass==1 ? "ALT-00007: Query failed. STRING_LENGTH" :
                                              "ALT-00007: Query failed. BAD_ENCODING";
                EXPECT(!ascii(t,msg,strlen(reason)*t.unit,reason));
            }
            continue;
        }
        EXPECT(!rc);
        flag=123;
        received=99;
        memset(out,0x55,sizeof(out));
        EXPECT(!t.q.fetch(t.stmt,t.err,1,2,0) && sum==k+2);
        if (pass==4 || pass==5) {
            EXPECT(flag==-1 && received==0 && out[0]==0x55);
        } else {
            EXPECT(!flag && received==bytes && !memcmp(out,sample,bytes) && out[bytes]==0x55);
        }
        EXPECT(t.q.fetch(t.stmt,t.err,1,2,0)==100);
    }
    EXPECT(!t.q.fetch(neighbor.stmt,t.err,1,2,0) && value==23);
    EXPECT(!a.drop(neighbor.stmt,4));
    return 0;
}

static int run(Api a,SessionApi s,Sql q,U unit) {
    P env=NULL,server=NULL,user=NULL,stmt=NULL,svc=NULL,err=NULL;
    EXPECT(!a.env(&env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!a.alloc(env,&server,8,0,NULL) && !a.alloc(env,&svc,3,0,NULL));
    EXPECT(!a.alloc(env,&user,9,0,NULL) && !a.alloc(env,&err,2,0,NULL));
    EXPECT(!a.alloc(env,&stmt,4,0,NULL));
    const unsigned char *target=unit==2 ? (const unsigned char *)L"127.0.0.1:1/ALTORA_P0" : local_target;
    WCHAR wide[]=L"altora";
    char narrow[]="altora";
    EXPECT(!a.attach(server,err,target,TARGET_BYTES*unit,0));
    EXPECT(!s.set(svc,3,server,0,6,err));
    EXPECT(!s.set(user,9,unit==2 ? (P)wide : (P)narrow,6*unit,22,err));
    EXPECT(!s.begin(svc,err,user,1,0));
    Test t={s,q,svc,stmt,err,unit};
    // Invalid narrow bytes or a lone high surrogate must not become U+FFFD.
    static const unsigned char bad_narrow[]={0x98};
    static const unsigned char bad_wide[]={0x00,0xd8};
    EXPECT(q.prepare(stmt,err,unit==2 ? bad_wide : bad_narrow,unit,1,0)==-1);
    EXPECT(!bound_select(a,env,t,SQLT_CHR) && !bound_select(a,env,t,SQLT_STR));
    EXPECT(!catalog(t) && !mixed(t) && !demo(t));
    EXPECT(!prepare(t,L"select '' as empty_text from dual"));
    EXPECT(!q.execute(svc,stmt,err,0,0,NULL,NULL,0));
    P def=NULL;
    unsigned char untouched[2]={0x66,0x77};
    EXPECT(!q.define(stmt,&def,err,1,untouched,2,SQLT_CHR,NULL,NULL,NULL,0));
    EXPECT(q.fetch(stmt,err,1,2,0)==-1 && !row_counts(t,0,0));
    EXPECT(untouched[0]==0x66 && untouched[1]==0x77);
    EXPECT(!a.drop(stmt,4) && !q.end(svc,err,user,0));
    EXPECT(!s.detach(server,err,0) && !a.drop(env,1));
    return 0;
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
    puts("PASS SQL text x86");
    return 0;
}
