// Independent OCI caller for the fixed, local ALT-6 test profile.
// Values go to the synthetic test output only, never to the adapter trace.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include "sql-test.h"

static const unsigned char sample[]=
    "select 1 as k, :delta + 10 as amount from dual "
    "union all select 2, 20 from dual union all select 3, 30 from dual "
    "union all select 4, 40 from dual union all select 5, 50 from dual order by 1";

// Repeat the observed two-column format with a shared output handle variable.
// Then reprepare the statement for a single aggregated value.
static int check_window(SessionApi s,Sql q,LoginHandles h,P stmt) {
    static const unsigned char window[]=
        "select 1 as k, 17 as amount from sys.dual "
        "union all select 2, 20 from dual union all select 3, 30 from dual order by 1";
    EXPECT(!q.prepare(stmt,h.error,window,sizeof(window)-1,1,0));
    EXPECT(!q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0));
    U cols=0;
    EXPECT(!s.read(stmt,4,&cols,NULL,18,h.error) && cols==2);
    double data[2][2]={{0}};
    P def=NULL,first=NULL;
    for (U col=0;col<2;col++) {
        P param=NULL;
        H type=0;
        EXPECT(!q.param(stmt,4,h.error,&param,col+1));
        EXPECT(!s.read(param,53,&type,NULL,2,h.error) && type==2);
        EXPECT(!q.free_desc(param,53));
        EXPECT(!q.define(stmt,&def,h.error,col+1,data[col],sizeof(double),4,NULL,NULL,NULL,0));
        EXPECT(def && def!=first);
        first=def;
    }
    U n=0;
    EXPECT(!q.fetch2(stmt,h.error,2,2,0,0));
    EXPECT(!s.read(stmt,4,&n,NULL,197,h.error) && n==2);
    EXPECT(data[0][0]==1 && data[1][0]==17 && data[0][1]==2 && data[1][1]==20);
    EXPECT(q.fetch2(stmt,h.error,2,2,0,0)==100);
    EXPECT(!s.read(stmt,4,&n,NULL,197,h.error) && n==1);
    EXPECT(data[0][0]==3 && data[1][0]==30);

    static const unsigned char count[]="select /* probe */ count(*) as total from sys.dual";
    EXPECT(!q.prepare(stmt,h.error,count,sizeof(count)-1,1,0));
    EXPECT(!q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0));
    EXPECT(!s.read(stmt,4,&cols,NULL,18,h.error) && cols==1);
    P param=NULL;
    unsigned char *label=NULL;
    U size=0;
    EXPECT(!q.param(stmt,4,h.error,&param,1));
    EXPECT(!s.read(param,53,&label,&size,4,h.error) && label && size==5 && !memcmp(label,"TOTAL",5));
    EXPECT(!q.free_desc(param,53));
    def=NULL;
    I total=0;
    EXPECT(!q.define(stmt,&def,h.error,1,&total,sizeof(total),3,NULL,NULL,NULL,0));
    EXPECT(!q.fetch(stmt,h.error,1,2,0) && total==1);
    EXPECT(!s.read(stmt,4,&n,NULL,197,h.error) && n==1);
    EXPECT(q.fetch(stmt,h.error,1,2,0)==100);
    EXPECT(!s.read(stmt,4,&n,NULL,197,h.error) && n==0);
    return 0;
}

static int run(HMODULE dll,const unsigned char *sql,U bytes,int positional,int offline,int disconnect) {
    Api a;
    Sql q;
    SessionApi s;
    LoginHandles h={0};
    EXPECT(!bind_api(dll,&a) && !bind_session(dll,&s) && !bind_sql(dll,&q));
    EXPECT(!prepare_login(a,&h));
    EXPECT(!a.attach(h.server,h.error,local_target,TARGET_BYTES,0));
    EXPECT(!s.set(h.svc,3,h.server,0,6,h.error));
    EXPECT(!s.set(h.svc,3,h.session,0,7,h.error));
    char name[]="altora";
    EXPECT(!s.set(h.session,9,name,6,22,h.error));
    EXPECT(!s.begin(h.svc,h.error,h.session,1,0));
    P stmt=NULL,bind=NULL;
    EXPECT(!a.alloc(h.env,&stmt,4,0,NULL));
    const unsigned char bad[]="select PRIVATE_FIXTURE from dual";
    EXPECT(q.prepare(stmt,h.error,bad,sizeof(bad)-1,1,0)==-1);
    unsigned char msg[256];
    I code=0;
    EXPECT(!a.get(h.error,1,NULL,&code,msg,sizeof(msg),2) && code && msg[0]);
    EXPECT(!strstr((const char *)msg,"PRIVATE_FIXTURE"));
    int rc=q.prepare(stmt,h.error,sql,bytes,1,0);
    if (offline) {
        EXPECT(rc==-1);
        EXPECT(q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0)!=0);
    } else {
        EXPECT(rc==0);
        I delta=7;
        if (positional) EXPECT(!q.bypos(stmt,&bind,h.error,1,&delta,4,3,NULL,NULL,NULL,0,NULL,0));
        else EXPECT(!q.byname(stmt,&bind,h.error,(const unsigned char *)":delta",6,&delta,4,3,NULL,NULL,NULL,0,NULL,0));
        EXPECT(bind);
        I data[2][2];
        unsigned char numbers[2][2][22];
        int16_t ind[2][2];
        H len[2][2],status[2][2];
        P def[2]={NULL,NULL};
        for (U pass=0;pass<(disconnect ? 1u : 2u);pass++) {
            delta=pass ? -3 : 7;
            int use_number=sql==sample && pass;
            EXPECT(!q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0));
            U cols=0;
            EXPECT(!s.read(stmt,4,&cols,NULL,18,h.error) && cols==2);
            printf("RUN %d\n",(int)delta);
            for (U col=0;col<2;col++) {
                P param=NULL;
                EXPECT(!q.param(stmt,4,h.error,&param,col+1));
                unsigned char *label=NULL;
                U size=0;
                H type=0;
                EXPECT(!s.read(param,53,&label,&size,4,h.error) && label && size && size<=30);
                EXPECT(!s.read(param,53,&type,NULL,2,h.error) && type==2);
                if (sql==sample) {
                    const char *expected=col ? "AMOUNT":"K";
                    EXPECT(strlen(expected)==size && !memcmp(label,expected,size));
                }
                printf("%.*s%c",(int)size,label,col ? '\n':',');
                EXPECT(!q.free_desc(param,53));
                P buffer=use_number ? (P)numbers[col] : (P)data[col];
                EXPECT(!q.define(stmt,&def[col],h.error,col+1,buffer,use_number ? 22 : 4,
                                 use_number ? type : 3,ind[col],len[col],status[col],0));
            }
            U total=0;
            for (;;) {
                memset(ind,0xff,sizeof(ind));memset(len,0,sizeof(len));memset(status,0xff,sizeof(status));
                rc=pass ? q.fetch(stmt,h.error,2,2,0) : q.fetch2(stmt,h.error,2,2,0,0);
                U n=99,seen=0;
                EXPECT(!s.read(stmt,4,&n,NULL,197,h.error) && n<=2);
                EXPECT(rc==(n<2 ? 100:0));
                EXPECT(!s.read(stmt,4,&seen,NULL,9,h.error) && seen==total+n);
                if (!n) break;
                printf("BATCH %u\n",(unsigned)n);
                for (U i=0;i<n;i++) {
                    total++;
                    for (U j=0;j<2;j++) {
                        EXPECT(ind[j][i]==0 && status[j][i]==0);
                        if (use_number) {
                            // All sample values are 1..99, one base-100 digit.
                            const unsigned char *n=numbers[j][i];
                            EXPECT(len[j][i]==2 && n[0]==193 && n[1]>=2 && n[1]<=100);
                            data[j][i]=n[1]-1;
                        } else EXPECT(len[j][i]==4);
                    }
                    if (sql==sample) {
                        EXPECT(data[0][i]==(I)total);
                        EXPECT(data[1][i]==(I)total*10+(total==1 ? delta:0));
                    }
                    printf("%d,%d\n",(int)data[0][i],(int)data[1][i]);
                }
                EXPECT(total<=1024);
                if (disconnect) {
                    EXPECT(total==2);
                    puts("WAIT");
                    fflush(stdout);
                    EXPECT(getchar()=='X');
                    EXPECT(q.fetch2(stmt,h.error,2,2,0,0)==-1);
                    EXPECT(!s.read(stmt,4,&n,NULL,197,h.error) && n==0);
                    EXPECT(q.execute(h.svc,stmt,h.error,0,0,NULL,NULL,0)==-1);
                    break;
                }
            }
            EXPECT(disconnect || sql!=sample || total==5);
        }
    }
    if (sql==sample && !offline && !disconnect) EXPECT(!check_window(s,q,h,stmt));
    EXPECT(!a.drop(stmt,4));
    EXPECT(!q.end(h.svc,h.error,h.session,0));
    EXPECT(!s.detach(h.server,h.error,0));
    EXPECT(!release_login(a,h));
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    if (argc<2 || argc>3) return 2;
    HMODULE dll=LoadLibraryW(argv[1]);
    EXPECT(dll);
    int offline=argc==3 && !wcscmp(argv[2],L"--offline");
    int disconnect=argc==3 && !wcscmp(argv[2],L"--disconnect");
    if (argc==3 && !offline && !disconnect) {
        FILE *f=_wfopen(argv[2],L"rb");
        EXPECT(f);
        static unsigned char input[65537];
        size_t n=fread(input,1,sizeof(input),f);
        EXPECT(n && n<sizeof(input) && !ferror(f));
        fclose(f);
        EXPECT(!run(dll,input,(U)n,1,0,0));
    } else EXPECT(!run(dll,sample,sizeof(sample)-1,0,offline,disconnect));
    EXPECT(FreeLibrary(dll));
    puts(disconnect ? "PASS disconnect" : offline ? "PASS offline" : "PASS SQL x86");
    return 0;
}
