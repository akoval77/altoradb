// ALT-69, ALT-62. Independent x86 caller, over the same OCI login as SELECT.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

enum { SQLT_CHR=1, SQLT_INT=3, SQLT_STR=5, SQLT_VNU=6 };
static Api a;
static SessionApi s;
static Sql q;
static U unit;
static LoginHandles h;

static int begin(LoginHandles l) {
    WCHAR wide[]=L"altora";
    char narrow[]="altora";
    EXPECT(!s.set(l.svc,3,l.server,0,6,l.error));
    EXPECT(!s.set(l.session,9,unit==2 ? (P)wide : (P)narrow,6*unit,22,l.error));
    return s.begin(l.svc,l.error,l.session,1,0);
}

static int prepare(P stmt,const WCHAR *sql) {
    if (unit==2) return q.prepare(stmt,h.error,(const unsigned char *)sql,2*wcslen(sql),1,0);
    char cp[2048];
    BOOL replaced=FALSE;
    int n=WideCharToMultiByte(1251,WC_NO_BEST_FIT_CHARS,sql,-1,cp,sizeof(cp),NULL,&replaced);
    EXPECT(n>1 && !replaced);
    return q.prepare(stmt,h.error,(const unsigned char *)cp,n-1,1,0);
}

static int execute(P stmt) {
    return q.execute(h.svc,stmt,h.error,1,0,NULL,NULL,0);
}

static int failure(I code,const char *reason) {
    unsigned char msg[256];
    I actual=0;
    EXPECT(!a.get(h.error,1,NULL,&actual,msg,sizeof(msg),2) && actual==code);
    if (reason) {
        char expected[128];
        snprintf(expected,sizeof(expected),"ALT-00007: Query failed. %s",reason);
        for (U i=0;i<=strlen(expected);i++)
            EXPECT(msg[i*unit]==expected[i] && (unit==1 || !msg[i*unit+1]));
    }
    return 0;
}

typedef struct {
    union { unsigned char data[64]; I number; };
    int16_t ind;
    H len,rc;
} Slot;

static int bind_slot(P st,U pos,Slot *v,I size,H type) {
    P bind=NULL;
    return q.bypos(st,&bind,h.error,pos,v->data,size,type,&v->ind,&v->len,&v->rc,0,NULL,0);
}

static int number(Slot *v,I n) {
    return !v->ind && !v->rc && v->len==4 && v->number==n;
}

static int block_metadata(P st,U slots,U type) {
    const U attributes[][3]={{190,4,slots},{18,4,0},{197,4,0},{9,4,0},{24,2,type}};
    for (U i=0;i<ARRAYSIZE(attributes);i++) {
        U n=0,bytes=0;
        EXPECT(!s.read(st,4,&n,&bytes,attributes[i][0],h.error));
        EXPECT(bytes==attributes[i][1] && n==attributes[i][2]);
    }
    return 0;
}

static int metadata(P st,U slots) {
    return block_metadata(st,slots,8);
}

static int nullable(P st) {
    // The standalone C client accepts DML. OCI must reject and free each plan.
    const WCHAR *dml[]={L"insert into t_check values (2,3)",L"update t_check set v$col=:v where id=1",
                        L"delete from t_check where id=1"};
    for (int i=0;i<18;i++) EXPECT(prepare(st,dml[i%3])==-1 && !failure(7,"REJECTED"));
    EXPECT(execute(st)==-1 && !failure(4,NULL));
    EXPECT(!prepare(st,L"select id, v$col from t_check order by id"));
    Slot v[2],before[2];
    memset(v,0x69,sizeof(v));
    memcpy(before,v,sizeof(v));
    P def=NULL;
    EXPECT(!q.define(st,&def,h.error,1,v[0].data,4,SQLT_INT,&v[0].ind,&v[0].len,&v[0].rc,0));
    for (int pass=0;pass<2;pass++) {
        EXPECT(!q.define(st,&def,h.error,2,v[1].data,4,SQLT_INT,pass ? &v[1].ind : NULL,&v[1].len,&v[1].rc,0));
        EXPECT(!q.execute(h.svc,st,h.error,0,0,NULL,NULL,0));
        if (!pass) {
            EXPECT(q.fetch(st,h.error,1,2,0)==-1 && !memcmp(v,before,sizeof(v)));
        } else {
            EXPECT(!q.fetch(st,h.error,1,2,0) && number(v,1));
            EXPECT(v[1].ind==-1 && !v[1].len && !v[1].rc && v[1].number==before[1].number);
        }
    }
    return 0;
}

static const WCHAR read_line[]=L"begin sys.dbms_output.get_line(status=>:Result, line=>:Line); end;";
static const WCHAR put_line[]=L"begin dbms_output.put_line(item=>:block_sentinel); end;";

// A failed GET_LINE must preserve both outputs and the queue. The last
// registration is intentionally too short by one unit, even for Cyrillic.
static int read_once(P get,H type,const void *text,U bytes,U utf8) {
    Slot v[2],before[2];
    memset(v,0x51,sizeof(v[0]));
    memset(v+1,0x62,sizeof(v[1]));
    memcpy(before,v,sizeof(v));
    EXPECT(!bind_slot(get,1,v,4,SQLT_INT));
    U capacity=(utf8+(type==SQLT_STR))*unit;
    EXPECT(!bind_slot(get,2,v+1,capacity-unit,type));
    EXPECT(execute(get)==-1 && !failure(7,"OUT_CAPACITY") && !memcmp(v,before,sizeof(v)));
    EXPECT(!bind_slot(get,2,v+1,capacity,type));
    EXPECT(!execute(get) && number(v,0));
    EXPECT(!v[1].ind && !v[1].rc && v[1].len==bytes && !memcmp(v[1].data,text,bytes));
    if (type==SQLT_STR) for (U i=0;i<unit;i++) EXPECT(!v[1].data[bytes+i]);
    EXPECT(v[1].data[bytes+(type==SQLT_STR ? unit : 0)]==0x62);
    EXPECT(!metadata(get,2) && q.fetch(get,h.error,1,2,0)==-1 && !failure(4,NULL));
    return 0;
}

static int empty(P svc,P get,int queued) {
    Slot status,line;
    memset(&status,0x35,sizeof(status));
    memset(&line,0x67,sizeof(line));
    EXPECT(!bind_slot(get,1,&status,4,SQLT_INT) && !bind_slot(get,2,&line,unit,SQLT_STR));
    EXPECT(!q.execute(svc,get,h.error,1,0,NULL,NULL,0) && number(&status,!queued));
    EXPECT(line.ind==(queued ? 0 : -1) && !line.len && !line.rc);
    for (U i=0;i<sizeof(line.data);i++) EXPECT(line.data[i]==(queued && i<unit ? 0 : 0x67));
    return 0;
}

static int cursor(P st,P put,P get,P disable) {
    I id=0;
    P def=NULL;
    EXPECT(!prepare(st,L"select 1 from dual union all select 2 from dual"));
    EXPECT(!q.define(st,&def,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!q.execute(h.svc,st,h.error,0,0,NULL,NULL,0) && !q.fetch(st,h.error,1,2,0) && id==1);
    EXPECT(!prepare(disable,L"begin dbms_output.disable; end;"));
    EXPECT(!prepare(get,read_line) && !metadata(get,2));
    P param=NULL,wrong=NULL;
    EXPECT(q.param(get,4,h.error,&param,1)==-1 && !param);
    EXPECT(q.define(get,&wrong,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0)==-1 && !wrong);
    EXPECT(!prepare(put,put_line) && !metadata(put,1));
    Slot v={0};
    const void *sample=unit==2 ? (const void *)L"ёж" : (const void *)"\xb8\xe6";
    memcpy(v.data,sample,2*unit);
    v.len=2*unit;
    v.rc=43;
    P bind=NULL;
    const unsigned char *name=unit==2 ? (const unsigned char *)L":BLOCK_sentinel"
                                     : (const unsigned char *)":BLOCK_sentinel";
    EXPECT(!q.byname(put,&bind,h.error,name,15*unit,v.data,64,SQLT_CHR,&v.ind,&v.len,&v.rc,0,NULL,0));
    EXPECT(!execute(put) && !v.rc && v.len==2*unit && !v.ind && !memcmp(v.data,sample,v.len));
    const void *second=unit==2 ? (const void *)L"\U0001F680" : (const void *)"ABCD";
    memcpy(v.data,second,4);
    v.len=4;
    EXPECT(!execute(put));
    v.len=0;
    EXPECT(!execute(put));
    v.ind=-1;
    v.len=UINT16_MAX;
    v.rc=75;
    EXPECT(!execute(put) && !v.rc && v.ind==-1 && v.len==UINT16_MAX);
    EXPECT(!read_once(get,SQLT_CHR,sample,2*unit,4));
    EXPECT(!q.fetch(st,h.error,1,2,0) && id==2);
    EXPECT(!read_once(get,SQLT_STR,second,4,4));
    EXPECT(!empty(h.svc,get,1) && !empty(h.svc,get,1) && !empty(h.svc,get,0));
    EXPECT(!execute(put) && !execute(disable) && !execute(put) && !empty(h.svc,get,0));
    EXPECT(q.fetch2(st,h.error,1,2,0,0)==100);
    return 0;
}
// The second GET_LINE must roll the first one back on failure. Check both
// values and all auxiliary fields, including those of the first GET_LINE.
static int compound(P st,P get) {
    EXPECT(!prepare(st,L"begin dbms_output.put_line('ab'); dbms_output.put_line('ёж'); end;"));
    EXPECT(!execute(st));
    EXPECT(!prepare(st,L"begin dbms_output.get_line(:a,:s); "
                       L"dbms_output.get_line(status=>:t,line=>:b); end;"));
    Slot v[4],before[4];
    for (U i=0;i<4;i++) memset(v+i,0x41+i,sizeof(Slot));
    memcpy(before,v,sizeof(v));
    P bind=NULL;
    EXPECT(q.bypos(st,&bind,h.error,2,v[1].data,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0)==-1);
    EXPECT(!failure(10,NULL) && !bind);
    EXPECT(!bind_slot(st,1,v,2*unit,SQLT_CHR));
    EXPECT(!bind_slot(st,2,v+1,4,SQLT_INT));
    EXPECT(!bind_slot(st,3,v+2,4,SQLT_INT));
    EXPECT(execute(st)==-1 && !failure(10,NULL));
    EXPECT(q.bypos(st,&bind,h.error,4,v[3].data,64,SQLT_CHR,NULL,&v[3].len,NULL,0,NULL,0)==-1);
    EXPECT(!failure(10,NULL) && !bind);
    EXPECT(!q.bypos(st,&bind,h.error,4,v[3].data,64,SQLT_CHR,&v[3].ind,&v[3].len,&v[2].len,0,NULL,0));
    EXPECT(execute(st)==-1 && !failure(10,NULL)); // rcode aliases another length.
    EXPECT(!bind_slot(st,4,v+3,3*unit,SQLT_CHR));
    EXPECT(execute(st)==-1 && !failure(7,"OUT_CAPACITY") && !memcmp(v,before,sizeof(v)));
    EXPECT(!bind_slot(st,4,v+3,4*unit,SQLT_CHR));
    EXPECT(!execute(st) && number(v+1,0) && number(v+2,0));
    EXPECT(!v[0].rc && !v[0].ind && v[0].len==2*unit && v[0].data[0]=='a' && v[0].data[unit]=='b');
    EXPECT(!v[3].rc && !v[3].ind && v[3].len==2*unit);
    EXPECT(!memcmp(v[3].data,unit==2 ? (const void *)L"ёж" : (const void *)"\xb8\xe6",2*unit));
    return empty(h.svc,get,0);
}

// When IF skips the assignment, pure OUT is NULL and IN OUT retains its
// original input. Repeated names have just one slot, regardless of case.
static int conditional(P st,P get) {
    EXPECT(!prepare(st,L"begin if :flag = 1 then dbms_output.get_line(:a,:b); end if; end;"));
    Slot flag={0},line,status;
    flag.len=4;
    memset(&line,0x63,sizeof(line));
    memset(&status,0x56,sizeof(status));
    EXPECT(!bind_slot(st,1,&flag,4,SQLT_INT));
    EXPECT(!bind_slot(st,2,&line,64,SQLT_STR) && !bind_slot(st,3,&status,4,SQLT_INT));
    EXPECT(!execute(st) && number(&flag,0));
    EXPECT(line.ind==-1 && !line.len && !line.rc && line.data[0]==0x63);
    EXPECT(status.ind==-1 && !status.len && !status.rc && status.number==0x56565656);

    EXPECT(!prepare(st,L"begin dbms_output.put_line('OK'); end;") && !execute(st));
    EXPECT(!prepare(st,L"begin if :n = -1 then dbms_output.put_line(:Text); "
                       L"else if :N = 1 then dbms_output.get_line(:tEXT,:n); end if; end if; end;"));
    EXPECT(!metadata(st,2));
    P n=NULL,text=NULL;
    const unsigned char *name=unit==2 ? (const unsigned char *)L"n" : (const unsigned char *)"n";
    EXPECT(!q.byname(st,&n,h.error,name,unit,&flag.number,4,SQLT_INT,&flag.ind,&flag.len,&flag.rc,0,NULL,0));
    EXPECT(q.bypos(st,&text,h.error,2,line.data,64,SQLT_STR,NULL,NULL,NULL,0,NULL,0)==-1);
    memset(&line,0,sizeof(line));
    memcpy(line.data,unit==2 ? (const void *)L"ёж" : (const void *)"\xb8\xe6",2*unit);
    line.len=2*unit;
    line.rc=56;
    flag.rc=45;
    flag.number=INT32_MIN;
    EXPECT(!bind_slot(st,2,&line,3*unit,SQLT_STR));
    EXPECT(execute(st)==-1 && !failure(7,"OUT_CAPACITY") && flag.rc==45 && line.rc==56);
    EXPECT(!bind_slot(st,2,&line,5*unit,SQLT_STR));
    flag.len=3;
    EXPECT(execute(st)==-1 && !failure(10,NULL) && flag.rc==45 && line.rc==56);
    flag.len=4;
    EXPECT(!execute(st) && number(&flag,INT32_MIN) && line.len==2*unit && !line.ind && !line.rc);
    flag.number=1;
    EXPECT(!execute(st) && number(&flag,0) && line.len==2*unit && !line.ind && !line.rc);
    EXPECT(!memcmp(line.data,unit==2 ? (const void *)L"OK" : (const void *)"OK",3*unit));
    flag.number=-1;
    EXPECT(!execute(st) && number(&flag,-1));
    EXPECT(!read_once(get,SQLT_CHR,line.data,2*unit,2));
    return empty(h.svc,get,0);
}

static int invalid(P put,P get) {
    Slot v={0},copy;
    P b=NULL,other=NULL;
    v.rc=89;
    v.len=2*unit;
    memcpy(v.data,unit==2 ? (const void *)L"ABC" : (const void *)"ABC",3*unit);
    EXPECT(!q.bypos(put,&b,h.error,1,v.data,64,SQLT_STR,&v.ind,&v.len,&v.rc,0,NULL,0));
    EXPECT(!q.bypos(get,&other,h.error,1,v.data,4,SQLT_INT,&v.ind,NULL,NULL,0,NULL,0));
    EXPECT(q.bypos(put,&other,h.error,1,v.data,64,SQLT_STR,NULL,NULL,NULL,0,NULL,0)==-2);
    EXPECT(q.bypos(put,&b,h.error,1,v.data,4,SQLT_INT,NULL,NULL,NULL,0,NULL,0)==-1);
    EXPECT(q.bypos(put,&b,h.error,1,v.data,64,SQLT_CHR,NULL,NULL,NULL,0,NULL,0)==-1);
    EXPECT(q.bypos(put,&b,h.error,0,v.data,64,SQLT_STR,NULL,NULL,NULL,0,NULL,0)==-1);
    EXPECT(q.bypos(put,&b,h.error,1,NULL,64,SQLT_STR,NULL,NULL,NULL,0,NULL,0)==-1);
    EXPECT(q.bypos(put,&b,h.error,1,v.data,64,SQLT_STR,NULL,NULL,NULL,1,NULL,0)==-1);
    EXPECT(q.bypos(put,&b,h.error,1,v.data,64,SQLT_STR,NULL,NULL,NULL,0,NULL,2)==-1);
    const I bad[]={-1,0,65536,INT32_MAX};
    for (U i=0;i<ARRAYSIZE(bad);i++)
        EXPECT(q.bypos(put,&b,h.error,1,v.data,bad[i],SQLT_STR,NULL,NULL,NULL,0,NULL,0)==-1);
    if (unit==2) EXPECT(bind_slot(put,1,&v,5,SQLT_STR)==-1);
    const U modes[][4]={{0,0,0,0},{2,0,0,0},{1,1,0,0},{1,0,0,16},{1,0,0,1},{1,0,1,0},{1,0,2,0}};
    memcpy(&copy,&v,sizeof(v));
    for (U i=0;i<ARRAYSIZE(modes);i++) {
        const U *m=modes[i];
        EXPECT(q.execute(h.svc,put,h.error,m[0],m[1],m[2]==1 ? &v : NULL,m[2]==2 ? &v : NULL,m[3])==-1);
        EXPECT(!failure(3,NULL) && !memcmp(&copy,&v,sizeof(v)));
    }
    EXPECT(execute(put)==-1 && !failure(10,NULL)); // no terminator at alenp
    v.len=3*unit;
    EXPECT(!execute(put) && !v.rc); // failed rebinds preserved the original STR
    EXPECT(!read_once(get,SQLT_CHR,v.data,v.len,3) && !empty(h.svc,get,0));
    memcpy(&v,&copy,sizeof(v));
    v.data[unit]=0;
    EXPECT(execute(put)==-1 && !failure(10,NULL)); // earlier terminator
    EXPECT(!bind_slot(put,1,&v,64,SQLT_CHR));
    EXPECT(execute(put)==-1 && !failure(7,"BAD_ENCODING"));
    v.len=65;
    EXPECT(execute(put)==-1 && !failure(10,NULL));
    if (unit==2) {
        v.len=3;
        EXPECT(execute(put)==-1 && !failure(10,NULL));
    }
    v.len=unit;
    if (unit==1) v.data[0]=0x98;
    else v.data[1]=0xd8;
    EXPECT(execute(put)==-1 && !failure(7,"BAD_ENCODING"));
    v.ind=-2;
    EXPECT(execute(put)==-1 && !failure(10,NULL) && v.rc==89);
    memcpy(&v,&copy,sizeof(v));
    EXPECT(!q.bypos(put,&b,h.error,1,v.data,3*unit,SQLT_STR,NULL,NULL,&v.rc,0,NULL,0));
    EXPECT(execute(put)==-1 && !failure(10,NULL) && !memcmp(&copy,&v,sizeof(v)));
    EXPECT(!q.bypos(put,&b,h.error,1,v.data,4*unit,SQLT_STR,NULL,NULL,&v.rc,0,NULL,0));
    EXPECT(!execute(put) && !v.rc);
    EXPECT(!read_once(get,SQLT_STR,v.data,3*unit,3));
    return empty(h.svc,get,0);
}
static int limits(P st,P put,P get,P enable) {
    enum { LIMIT=32767 };
    static unsigned char in[2*LIMIT],out[2*LIMIT+1];
    Slot status;
    H len=LIMIT*unit,rc=27,n=42,result=37;
    int16_t ind=34;
    P input=NULL,output=NULL;
    EXPECT(!q.bypos(put,&input,h.error,1,in,len,SQLT_CHR,NULL,&len,&rc,0,NULL,0));
    EXPECT(!q.bypos(get,&output,h.error,2,out,len,SQLT_CHR,&ind,&n,&result,0,NULL,0));
    EXPECT(!bind_slot(get,1,&status,4,SQLT_INT));
    memset(out,0x55,sizeof(out));
    if (unit==1) {
        // Every defined, non-NUL byte must survive both conversion directions.
        len=0;
        for (U i=1;i<=255;i++) if (i!=0x98) in[len++]=(unsigned char)i;
        EXPECT(!execute(put) && !rc && !execute(get) && number(&status,0));
        EXPECT(!result && !ind && n==254 && !memcmp(out,in,n) && out[n]==0x55);
    }
    len=LIMIT*unit;
    memset(in,0,sizeof(in));
    for (U i=0;i<len;i+=unit) in[i]='A';
    if (unit==1) in[0]=0xb8;
    else in[1]=4;
    rc=77;
    EXPECT(execute(put)==-1 && !failure(7,"STRING_LENGTH") && rc==77);
    in[0]='A';
    if (unit==2) in[1]=0;
    EXPECT(!prepare(st,L"begin dbms_output.enable(1); end;") && !execute(st));
    EXPECT(execute(put)==-1 && !failure(7,"ORU-10027") && rc==77);
    EXPECT(!execute(enable) && !execute(put) && !rc);
    EXPECT(!execute(get) && number(&status,0) && !result && !ind);
    EXPECT(n==len && !memcmp(in,out,len) && out[len]==0x55);
    EXPECT(!empty(h.svc,get,0));

    // The 32 payloads alone would fit, but the complete E frame exceeds
    // 1 MiB. Shorten the shared input to prove the same plan remains usable.
    WCHAR sql[1400]=L"begin if 1 = 0 then ";
    for (U i=1;i<=32;i++) {
        WCHAR action[40];
        swprintf(action,ARRAYSIZE(action),L"dbms_output.put_line(:p%u); ",(unsigned)i);
        wcscat(sql,action);
    }
    wcscat(sql,L"end if; end;");
    EXPECT(!prepare(st,sql) && !metadata(st,32));
    H codes[32];
    for (U i=0;i<32;i++) {
        P bind=NULL;
        codes[i]=i+1;
        EXPECT(!q.bypos(st,&bind,h.error,i+1,in,len,SQLT_CHR,NULL,&len,codes+i,0,NULL,0));
    }
    EXPECT(execute(st)==-1 && !failure(7,"FRAME_SIZE"));
    for (U i=0;i<32;i++) EXPECT(codes[i]==i+1);
    len-=8*unit;
    EXPECT(!execute(st));
    for (U i=0;i<32;i++) EXPECT(!codes[i]);
    return 0;
}

#define PLACEHOLDER(x) (unit==2 ? (const unsigned char *)L##x : (const unsigned char *)x)

static int named_int(P st,P *bind,const unsigned char *name,I bytes,Slot *v) {
    return q.byname(st,bind,h.error,name,bytes,v->data,4,SQLT_INT,&v->ind,NULL,NULL,0,NULL,0);
}

static int name_limits(P st) {
    const WCHAR block[]=L"declare a dbms_output.chararr; begin :v := 8; end;";
    EXPECT(!prepare(st,block));
    SYSTEM_INFO sys;
    GetSystemInfo(&sys);
    DWORD page=sys.dwPageSize,old;
    unsigned char *base=VirtualAlloc(NULL,2*page,MEM_COMMIT|MEM_RESERVE,PAGE_READWRITE);
    EXPECT(base && VirtualProtect(base+page,page,PAGE_NOACCESS,&old));
    unsigned char *edge=base+page-2*unit;
    memcpy(edge,PLACEHOLDER(":V"),2*unit);
    Slot v={0},other={0};
    P bind=NULL;
    EXPECT(!named_int(st,&bind,edge,2*unit,&v) && bind);
    P original=bind;
    const unsigned char non_ascii[]={0x80,0};
    struct { const unsigned char *name; I size; } bad[]={
        {NULL,-1},{edge,-1},{edge,-2},{edge,0},{edge,INT32_MAX},{edge,3*unit},
        {PLACEHOLDER(""),-1},{PLACEHOLDER(":"),-1},{PLACEHOLDER("::v"),-1},
        {PLACEHOLDER("v2"),-1},{PLACEHOLDER(":v\0x"),4*unit},{non_ascii,unit}
    };
    for (U i=0;i<ARRAYSIZE(bad);i++) {
        EXPECT(named_int(st,&bind,bad[i].name,bad[i].size,&other)==-1 && bind==original);
        EXPECT(!failure(10,NULL));
    }
    if (unit==2) EXPECT(named_int(st,&bind,edge,3,&other)==-1 && !failure(10,NULL));
    EXPECT(!execute(st) && v.number==8 && !other.number);
    memcpy(edge,PLACEHOLDER("v"),2*unit);
    EXPECT(!named_int(st,&bind,edge,-1,&other) && bind==original);
    EXPECT(!execute(st) && other.number==8);
    EXPECT(!prepare(st,block));
    EXPECT(named_int(st,&bind,edge,-1,&other)==-2 && bind==original);
    EXPECT(execute(st)==-1 && !failure(10,NULL)); // stale handle did not install a bind
    bind=NULL;
    EXPECT(!named_int(st,&bind,edge,2*unit,&v) && bind && bind!=original);
    EXPECT(!prepare(st,L"declare a dbms_output.chararr; begin :abcdefghijklmnopqrstuvwxyz1234 := 9; end;"));
    edge=base+page-32*unit;
    memcpy(edge,PLACEHOLDER(":abcdefghijklmnopqrstuvwxyz1234"),32*unit);
    bind=NULL;
    EXPECT(!named_int(st,&bind,edge,-1,&v) && !named_int(st,&bind,edge,32*unit,&v));
    edge[31*unit]='x';
    EXPECT(named_int(st,&bind,edge,-1,&other)==-1 && !failure(10,NULL));
    EXPECT(VirtualFree(base,0,MEM_RELEASE));
    EXPECT(!execute(st) && v.number==9 && other.number==8);
    return 0;
}

// A local collection on the server, eleven scalar OUT binds on the wire.
// Poisoned lengths and indicators must never become inputs, even for :qty.
static int batch(P st,P read,P write,P toggle) {
    WCHAR sql[1024]=L" -- begin\r\n /* begin */ dEcLaRe items sys.dbms_output.chararr; "
                    L"begin :qty := 10; sys.dbms_output.get_lines(lines => items, numlines => :Qty); ";
    for (unsigned i=1;i<=10;i++) {
        WCHAR action[80];
        swprintf(action,ARRAYSIZE(action),L"if :QTY >= %u then :piece%u := items(%u); end if; ",i,i,i);
        wcscat(sql,action);
    }
    wcscat(sql,L"end;");
    EXPECT(!prepare(read,sql));
    EXPECT(!block_metadata(read,11,9));
    Slot v[11],before[11],flag={0},limit={0};
    memset(v,0x6b,sizeof(v));
    P b=NULL;
    EXPECT(bind_slot(read,1,v,22,SQLT_VNU)==-1 && !failure(10,NULL));
    EXPECT(!named_int(read,&b,PLACEHOLDER(":Qty"),-1,v));
    for (unsigned i=9;i>=1;i--) {
        WCHAR wide[16];
        char narrow[16];
        swprintf(wide,ARRAYSIZE(wide),L":PIECE%u",i);
        snprintf(narrow,sizeof(narrow),":PIECE%u",i);
        const unsigned char *name=unit==2 ? (const unsigned char *)wide : (const unsigned char *)narrow;
        b=NULL;
        EXPECT(!q.byname(read,&b,h.error,name,strlen(narrow)*unit,v[i].data,i*unit,SQLT_CHR,
                         &v[i].ind,&v[i].len,&v[i].rc,0,NULL,0));
    }
    b=NULL;
    EXPECT(q.bypos(read,&b,h.error,11,v[10].data,64,SQLT_STR,NULL,NULL,NULL,0,NULL,0)==-1);
    EXPECT(!failure(10,NULL) && !b);
    EXPECT(q.bypos(read,&b,h.error,11,v[10].data,64,SQLT_CHR,&v[10].ind,NULL,NULL,0,NULL,0)==-1);
    EXPECT(!failure(10,NULL) && !b);
    EXPECT(!bind_slot(read,11,v+10,4*unit,SQLT_STR));
    EXPECT(!prepare(toggle,L"/* declare */ begin if :onoff = 1 then dbms_output.enable(:limit); "
                           L"else dbms_output.disable; end if; end;") && !metadata(toggle,2));
    limit.number=10000;
    P control=NULL,size=NULL;
    EXPECT(!named_int(toggle,&size,PLACEHOLDER("LIMIT"),-1,&limit));
    EXPECT(!named_int(toggle,&control,PLACEHOLDER(":OnOff"),7*unit,&flag));
    EXPECT(!execute(toggle));
    EXPECT(!prepare(write,L"begin dbms_output.put_line('a'); dbms_output.put_line('b'); "
                          L"dbms_output.put_line('c'); dbms_output.put_line('d'); dbms_output.put_line('e'); "
                          L"dbms_output.put_line('f'); dbms_output.put_line('g'); dbms_output.put_line('h'); "
                          L"dbms_output.put_line('i'); dbms_output.put_line('ёж'); dbms_output.put_line(null); end;"));
    EXPECT(!execute(write) && !execute(read) && !v->ind && v->number==0);
    EXPECT(!bind_slot(read,1,v,4,SQLT_INT));
    for (U i=1;i<=10;i++) EXPECT(v[i].ind==-1 && !v[i].len && !v[i].rc && v[i].data[0]==0x6b);

    I id=0;
    P def=NULL;
    EXPECT(!prepare(st,L"select 31 from dual union all select 32 from dual"));
    EXPECT(!q.define(st,&def,h.error,1,&id,4,SQLT_INT,NULL,NULL,NULL,0));
    EXPECT(!q.execute(h.svc,st,h.error,0,0,NULL,NULL,0) && !q.fetch(st,h.error,1,2,0) && id==31);
    flag.number=1;
    EXPECT(!execute(toggle) && !execute(write));
    memset(v,0x53,sizeof(v));
    memcpy(before,v,sizeof(v));
    // The last output needs four UTF-8 bytes plus the STR terminator.
    EXPECT(execute(read)==-1 && !failure(7,"OUT_CAPACITY") && !memcmp(v,before,sizeof(v)));
    EXPECT(!bind_slot(read,11,v+10,5*unit,SQLT_STR));
    EXPECT(!execute(read) && number(v,10) && !block_metadata(read,11,9));
    for (U i=1;i<=9;i++) {
        EXPECT(!v[i].ind && !v[i].rc && v[i].len==unit && v[i].data[0]=='a'+i-1);
        EXPECT((unit==1 || !v[i].data[1]) && v[i].data[unit]==0x53);
    }
    const void *last=unit==2 ? (const void *)L"ёж" : (const void *)"\xb8\xe6";
    EXPECT(!v[10].ind && !v[10].rc && v[10].len==2*unit && !memcmp(v[10].data,last,3*unit));
    EXPECT(v[10].data[3*unit]==0x53);
    EXPECT(!q.fetch(st,h.error,1,2,0) && id==32 && q.fetch(st,h.error,1,2,0)==100);

    // One queued empty line differs from a skipped assignment. Re-execution
    // initializes :qty again even when its preceding result was 0 or 1.
    EXPECT(!execute(read) && number(v,1) && !v[1].ind && !v[1].len && !v[1].rc);
    for (U i=2;i<=10;i++) EXPECT(v[i].ind==-1 && !v[i].len && !v[i].rc);
    EXPECT(!execute(read) && number(v,0) && v[1].ind==-1);
    EXPECT(q.fetch(read,h.error,1,2,0)==-1 && !failure(4,NULL));

    // Without the initial assignment the caller supplies an IN OUT count.
    EXPECT(!prepare(read,L"declare buf dbms_output.chararr; begin "
                         L"dbms_output.get_lines(numlines=>:take,lines=>buf); "
                         L"if :take > 0 then :head := buf(1); end if; end;"));
    EXPECT(!block_metadata(read,2,9) && !bind_slot(read,1,v,4,SQLT_INT));
    EXPECT(!bind_slot(read,2,v+1,3*unit,SQLT_STR));
    EXPECT(!prepare(write,L"begin dbms_output.put_line('XY'); end;") && !execute(write));
    v[0].number=-1;
    memcpy(before,v,sizeof(v));
    EXPECT(execute(read)==-1 && !failure(7,"INVALID_NUMLINES") && !memcmp(v,before,sizeof(v)));
    v[0].number=0;
    EXPECT(!execute(read) && number(v,0) && v[1].ind==-1);
    v[0].number=1;
    EXPECT(!execute(read) && number(v,1) && !v[1].ind && !v[1].rc && v[1].len==2*unit);
    EXPECT(!memcmp(v[1].data,unit==2 ? (const void *)L"XY" : (const void *)"XY",3*unit));

    // Rebind by name with just indicators. STR still needs its terminator.
    b=NULL;
    EXPECT(!named_int(read,&b,PLACEHOLDER("take"),-1,v));
    b=NULL;
    EXPECT(!q.byname(read,&b,h.error,PLACEHOLDER(":HEAD"),-1,v[1].data,3*unit,SQLT_STR,
                     &v[1].ind,NULL,NULL,0,NULL,0));
    EXPECT(!execute(write));
    memset(v[1].data,0x55,sizeof(v[1].data));
    v[0].number=2;
    EXPECT(!execute(read) && !v->ind && v->number==1 && !v[1].ind && v[1].data[3*unit]==0x55);
    EXPECT(!memcmp(v[1].data,unit==2 ? (const void *)L"XY" : (const void *)"XY",3*unit));
    return 0;
}

static int sessions(P st,P get) {
    const WCHAR save[]=L"begin dbms_output.put_line('block_sentinel'); end;";
    EXPECT(!prepare(st,save) && !execute(st));
    LoginHandles other=h;
    EXPECT(!a.alloc(h.env,&other.svc,3,0,NULL) && !a.alloc(h.env,&other.session,9,0,NULL));
    EXPECT(!begin(other));
    EXPECT(prepare(st,L"delete from t_check where id=1")==-1 && !failure(7,"REJECTED"));
    EXPECT(!prepare(st,read_line));
    EXPECT(q.execute(h.svc,st,h.error,1,0,NULL,NULL,16)==-1 && !failure(3,NULL));
    EXPECT(execute(st)==-1 && !failure(10,NULL));
    Slot status;
    unsigned char bytes[8]={0x45};
    int16_t ind=78;
    P b=NULL;
    EXPECT(!bind_slot(st,1,&status,4,SQLT_INT));
    EXPECT(!q.bypos(st,&b,h.error,2,bytes,sizeof(bytes),SQLT_STR,&ind,NULL,NULL,0,NULL,0));
    EXPECT(!q.execute(other.svc,st,h.error,1,0,NULL,NULL,0));
    EXPECT(number(&status,1) && ind==-1 && bytes[0]==0x45);
    EXPECT(execute(st)==-1 && !failure(4,NULL)); // now owned by the second login
    EXPECT(!q.end(other.svc,h.error,other.session,0));
    const void *sample=unit==2 ? (const void *)L"block_sentinel" : (const void *)"block_sentinel";
    EXPECT(!read_once(get,SQLT_STR,sample,14*unit,14) && !empty(h.svc,get,0));
    EXPECT(!prepare(st,save) && !execute(st));
    EXPECT(!q.end(h.svc,h.error,h.session,0) && !begin(h));
    EXPECT(execute(st)==-1 && !prepare(get,read_line) && !empty(h.svc,get,0));
    EXPECT(!prepare(st,save) && !execute(st)); // also starts with output disabled
    return empty(h.svc,get,0);
}

static int run(U width) {
    unit=width;
    memset(&h,0,sizeof(h));
    EXPECT(!a.env(&h.env,unit==2 ? 0x4000 : 3,NULL,NULL,NULL,NULL,0,NULL));
    EXPECT(!a.alloc(h.env,&h.server,8,0,NULL) && !a.alloc(h.env,&h.svc,3,0,NULL));
    EXPECT(!a.alloc(h.env,&h.session,9,0,NULL) && !a.alloc(h.env,&h.error,2,0,NULL));
    const unsigned char *target=unit==2 ? (const unsigned char *)L"127.0.0.1:1/ALTORA_P0" : local_target;
    EXPECT(!a.attach(h.server,h.error,target,TARGET_BYTES*unit,0) && !begin(h));
    P enable=NULL;
    EXPECT(!a.alloc(h.env,&enable,4,0,NULL));
    EXPECT(!prepare(enable,L"begin sys.dbms_output.enable(null); end;"));
    EXPECT(!execute(enable));
    P st=NULL,put=NULL,get=NULL,disable=NULL;
    EXPECT(!a.alloc(h.env,&st,4,0,NULL) && !a.alloc(h.env,&put,4,0,NULL));
    EXPECT(!a.alloc(h.env,&get,4,0,NULL) && !a.alloc(h.env,&disable,4,0,NULL));
    EXPECT(!cursor(st,put,get,disable) && !nullable(st));
    EXPECT(!execute(enable) && !invalid(put,get) && !conditional(st,get) && !compound(st,get));
    EXPECT(!limits(st,put,get,enable) && !name_limits(st));
    EXPECT(!batch(st,enable,put,disable) && !sessions(st,get));
    EXPECT(!q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0));
    return a.drop(h.env,1);
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE dll=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(dll && !bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!run(1) && !run(2));
    EXPECT(FreeLibrary(dll));
    puts("PASS SQL blocks x86");
    return 0;
}
