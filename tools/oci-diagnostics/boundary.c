// Host-independent contract tests against the packaged PE through its public ABI.
#include <windows.h>
#include "session-test.h"

static int callbacks;
static void * __cdecl never(void *ctx,size_t bytes) {
    (void)ctx; (void)bytes;
    ++callbacks;
    return NULL;
}

static int check(Api a,uint32_t mode) {
    void *e=NULL,*other=NULL,*extra=NULL,*s=NULL,*er=NULL,*err2=NULL,*bad=NULL;
    EXPECT(a.env(&e,mode,NULL,never,NULL,NULL,0,NULL)==-1 && !e && !callbacks);
    EXPECT(a.env(&e,mode,NULL,NULL,NULL,NULL,SIZE_MAX,&extra)==-1 && !e && !extra);
    EXPECT(a.env(&e,mode,NULL,NULL,NULL,NULL,8,&extra)==0 && e && extra);
    memset(extra,7,8);
    EXPECT(a.env(&other,mode,NULL,NULL,NULL,NULL,0,NULL)==0 && other && e!=other);
    EXPECT(a.alloc(e,&bad,99,0,NULL)==-1 && !bad);
    EXPECT(a.alloc(&bad,&bad,2,0,NULL)==-2 && !bad);
    EXPECT(a.alloc(e,&er,2,0,NULL)==0 && er);
    EXPECT(a.alloc(e,&err2,2,0,NULL)==0 && err2);
    EXPECT(a.alloc(other,&s,8,16,&extra)==0 && s && extra);
    memset(extra,9,16);
    EXPECT(a.alloc(er,&bad,2,0,NULL)==-2 && !bad);
    EXPECT(a.attach(s,er,NULL,0,0)==-2);
    EXPECT(a.drop(s,2)==-2);
    EXPECT(a.drop(other,1)==0 && a.drop(s,8)==-2);
    EXPECT(a.alloc(e,&s,8,0,NULL)==0 && s);
    unsigned char area[160];
    int32_t code=0;
    EXPECT(a.get(er,1,NULL,&code,area,sizeof(area),2)==100);
    EXPECT(a.attach(s,er,NULL,0,0)==-1);
    EXPECT(a.get(err2,1,NULL,&code,area,sizeof(area),2)==100);
    EXPECT(a.get(er,1,NULL,&code,area,sizeof(area),1)==-2);
    EXPECT(a.get(er,1,NULL,&code,NULL,0,2)==-1 && code==1);
    unsigned step=mode==0x4000 ? 2 : 1;
    for (unsigned len=0;len<=step*sizeof(MESSAGE)+1;len++) {
        memset(area,0x55,sizeof(area));
        code=0;
        int rc=a.get(er,1,NULL,&code,area+1,len,2);
        EXPECT(rc==(len<step*sizeof(MESSAGE) ? -1 : 0) && code==1);
        unsigned units=len/step;
        if (units>sizeof(MESSAGE)) units=sizeof(MESSAGE);
        EXPECT(area[0]==0x55);
        for (unsigned i=0;i<units;i++) {
            EXPECT(area[1+i*step]==(i+1==units ? 0 : MESSAGE[i]));
            if (step==2) EXPECT(area[2+i*step]==0);
        }
        for(unsigned i=units*step+1;i<sizeof(area);i++) EXPECT(area[i]==0x55);
    }
    EXPECT(a.get(er,2,NULL,&code,area,sizeof(area),2)==100);
    EXPECT(a.get(er,1,NULL,NULL,area,sizeof(area),2)==0);
    EXPECT(a.drop(er,2)==0 && a.drop(er,2)==-2);
    EXPECT(a.get(er,1,NULL,&code,area,sizeof(area),2)==-2);
    EXPECT(a.drop(e,1)==0 && a.drop(s,8)==-2 && a.drop(err2,2)==-2);
    return 0;
}

// A non-terminated target ends immediately before an inaccessible page.
// Credential values point inside that page and must never be read.
static int check_reads(Api a,SessionApi s,LoginHandles h) {
    SYSTEM_INFO sys;
    GetSystemInfo(&sys);
    DWORD page=sys.dwPageSize,old;
    unsigned char *base=VirtualAlloc(NULL,2*page,MEM_COMMIT|MEM_RESERVE,PAGE_READWRITE);
    EXPECT(base && VirtualProtect(base+page,page,PAGE_NOACCESS,&old));
    unsigned char *target=base+page-TARGET_BYTES;
    memcpy(target,local_target,TARGET_BYTES);
    EXPECT(a.attach(h.server,h.error,target,TARGET_BYTES,0)==0);
    unsigned char text[128];
    int32_t code=0;
    EXPECT(a.get(h.error,1,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(s.set(h.session,9,base+page,8,22,h.error)==0);
    EXPECT(s.set(h.session,9,base+page,8,23,h.error)==0);
    EXPECT(VirtualFree(base,0,MEM_RELEASE));
    return 0;
}

static int check_opt_in(Api a) {
    const char *disabled[]={"0","01","1 ","true"};
    for (unsigned i=0;i<ARRAYSIZE(disabled);i++) {
        LoginHandles h={0};
        EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_ATTACH",disabled[i]));
        EXPECT(prepare_login(a,&h)==0);
        EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_ATTACH","1"));
        EXPECT(a.attach(h.server,h.error,local_target,TARGET_BYTES,0)==-1);
        EXPECT(release_login(a,h)==0);
    }
    return 0;
}

static int check_local(HMODULE module,Api a) {
    SessionApi s;
    LoginHandles h={0},peer={0};
    EXPECT(bind_session(module,&s)==0);
    EXPECT(check_opt_in(a)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_ATTACH","1"));
    EXPECT(prepare_login(a,&h)==0 && prepare_login(a,&peer)==0);
    EXPECT(SetEnvironmentVariableA("ALTORA_OCI_LOCAL_ATTACH",NULL));
    void *server=h.server,*err=h.error,*svc=h.svc,*bound=NULL;
    int32_t code=0;
    unsigned char text[128]={0};

    static const unsigned char wrong[]="127.0.0.1:2/ALTORA_P0";
    static const unsigned char suffix[]=LOCAL_TARGET "/";
    static const unsigned char service[]="127.0.0.1:1/ALTORA_P1";
    static const unsigned char embedded[]="127.0.0.1:1/ALTORA_\0" "0";
    EXPECT(a.attach(server,err,NULL,TARGET_BYTES,0)==-1);
    EXPECT(a.attach(server,err,local_target,-1,0)==-1);
    EXPECT(a.attach(server,err,local_target,TARGET_BYTES-1,0)==-1);
    EXPECT(a.attach(server,err,local_target,TARGET_BYTES+1,0)==-1);
    EXPECT(a.attach(server,err,suffix,sizeof(suffix)-1,0)==-1);
    EXPECT(a.attach(server,err,embedded,sizeof(embedded)-1,0)==-1);
    EXPECT(a.attach(server,err,service,sizeof(service)-1,0)==-1);
    EXPECT(a.attach(server,err,wrong,sizeof(wrong)-1,0)==-1);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==0 && code==1);
    EXPECT(!memcmp(text,MESSAGE,sizeof(MESSAGE)));
    EXPECT(s.set(svc,3,server,0,6,h.second)==-1);
    EXPECT(check_reads(a,s,h)==0);

    // Use two attached servers so a failed operation cannot be attributed
    // to a missing attach instead of a wrong type or environment.
    EXPECT(a.attach(peer.server,err,local_target,TARGET_BYTES,0)==-2);
    EXPECT(a.attach(peer.server,peer.error,local_target,TARGET_BYTES,0)==0);
    EXPECT(s.set(svc,3,peer.server,0,6,err)==-2);
    EXPECT(s.set(svc,3,h.session,0,6,err)==-2);
    EXPECT(s.set(svc,3,server,0,6,peer.error)==-2);
    EXPECT(s.set(svc,3,peer.session,0,7,err)==-2);
    EXPECT(s.set(svc,3,h.session,0,7,err)==0);
    EXPECT(s.set(h.session,9,server,0,99,err)==-1);
    EXPECT(s.begin(svc,err,h.session,1,0)==-1);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(s.set(svc,3,server,0,6,err)==0);
    EXPECT(s.read(svc,3,&bound,NULL,6,peer.error)==-2);
    EXPECT(s.read(h.session,3,&bound,NULL,6,err)==-2);
    EXPECT(s.begin(svc,err,peer.session,1,0)==-2);
    EXPECT(s.begin(svc,peer.error,h.session,1,0)==-2);
    EXPECT(s.begin(svc,err,server,1,0)==-2);
    EXPECT(s.detach(server,peer.error,0)==-2);
    EXPECT(s.detach(svc,err,0)==-2);
    EXPECT(s.read(svc,3,&bound,NULL,6,err)==0 && bound==server);

    EXPECT(s.begin(svc,err,h.session,1,0)==-1);
    EXPECT(a.get(err,1,NULL,&code,NULL,0,2)==-1 && code==2);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==0 && code==2);
    EXPECT(!memcmp(text,SESSION_MESSAGE,sizeof(SESSION_MESSAGE)));
    EXPECT(a.get(err,2,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(a.get(h.second,1,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(s.detach(server,err,0)==0);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(s.read(svc,3,&bound,NULL,6,err)==-1);
    EXPECT(s.detach(server,err,0)==-1);

    // Retry with the same handles. Reattach and free must invalidate links.
    EXPECT(a.attach(server,err,local_target,TARGET_BYTES,0)==0);
    EXPECT(s.begin(svc,err,h.session,1,0)==-1);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(s.set(svc,3,server,0,6,err)==0);
    EXPECT(s.begin(svc,err,h.session,1,0)==-1);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==0 && code==2);
    EXPECT(a.attach(server,err,local_target,TARGET_BYTES,0)==0);
    EXPECT(a.get(err,1,NULL,&code,text,sizeof(text),2)==100);
    EXPECT(s.read(svc,3,&bound,NULL,6,err)==-1);
    EXPECT(s.set(svc,3,server,0,6,err)==0);
    EXPECT(a.drop(server,8)==0);
    EXPECT(s.read(svc,3,&bound,NULL,6,err)==-1);
    EXPECT(s.set(svc,3,server,0,6,err)==-2);
    EXPECT(s.detach(server,err,0)==-2);
    EXPECT(a.drop(h.env,1)==0);
    EXPECT(s.detach(peer.server,peer.error,0)==0);
    EXPECT(release_login(a,peer)==0);
    return 0;
}

int wmain(int argc,wchar_t **argv) {
    EXPECT(argc==2);
    HMODULE module=LoadLibraryExW(argv[1],NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
    EXPECT(module);
    Api a;
    EXPECT(bind_api(module,&a)==0);
    EXPECT(check(a,1)==0 && check(a,0x4000)==0);
    EXPECT(login(module)==0);
    EXPECT(check_local(module,a)==0);
    EXPECT(!GetModuleHandleW(L"oci.dll"));
    EXPECT(FreeLibrary(module));
    puts("PASS local target, opt-in, credential isolation, session errors and stale bindings");
    puts("PASS handles, isolation, invalid input, release, code, short buffers, narrow and UTF-16");
    return 0;
}
