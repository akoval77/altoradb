// Win32 OCI subset for the offline connection test. All state is local
// to this module. Local attach simulates a state change without opening a socket.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <string.h>

void trace_call(const char *format, ...) __attribute__((format(printf,1,2)));

enum { OK=0, ERROR_STATUS=-1, INVALID=-2, OCI_NO_DATA=100 };
enum { H_ENV=1, H_ERROR=2, H_SVC=3, H_STMT=4, H_BIND=5, H_DEFINE=6,
       H_DESCRIBE=7, H_SERVER=8, H_SESSION=9, H_TRANS=10 };
enum { UTF16_MODE=0x4000, UTF16_CHARSET=1000 };
enum { ATTR_SERVER=6, ATTR_SESSION=7, ATTR_USERNAME=22, ATTR_PASSWORD=23 };
enum { NO_ERROR_CODE=0, ATTACH_FAILED=1, SESSION_UNAVAILABLE=2 };
static const char attach_message[]="ALT-00001: Welcome to AltoraDB. Server is not running.";
static const char session_message[]="ALT-00002: AltoraDB local attach succeeded. Sessions are not available.";

typedef struct Handle {
    struct Handle *next, *env, *server, *session;
    uint32_t type;
    // SESSION.owner is non-NULL only during a successful synthetic login.
    struct Handle *owner;
    bool wide, local_attach, local_session, attached;
    uint8_t error_code;
} Handle;

// Validate by registry membership before accessing foreign handle values.
// Hold the registry lock across validation and use, including parent teardown.
static SRWLOCK registry=SRWLOCK_INIT;
static Handle *live;

static Handle *lookup(const void *p,uint32_t type) {
    for (Handle *h=live;h;h=h->next)
        if (h==p && h->type==type) return h;
    return NULL;
}

static int create(Handle *env,uint32_t type,size_t extra,void **user,void **out,bool wide) {
    if (!out || (extra && !user) || extra>SIZE_MAX-sizeof(Handle)) return ERROR_STATUS;
    Handle *h=HeapAlloc(GetProcessHeap(),HEAP_ZERO_MEMORY,sizeof(*h)+extra);
    if (!h) return ERROR_STATUS;
    h->env=env ? env : h;
    h->wide=env ? env->wide : wide;
    h->type=type;
    h->next=live;
    live=h;
    if (extra) *user=h+1;
    *out=h;
    return OK;
}

// All state transitions run under the registry lock. Binding a SESSION
// before login (as the IDE does) does not by itself create an active login.
static void clear_login(Handle *svc) {
    if (svc->session && svc->session->owner==svc) svc->session->owner=NULL;
    svc->session=NULL;
}

static void unlink_handle(Handle *owner) {
    if (owner->type==H_SVC) clear_login(owner);
    for (Handle *h=live;h;h=h->next) {
        if (h->server==owner) {
            clear_login(h);
            h->server=NULL;
        }
        if (h->session==owner) clear_login(h);
    }
}

// All children are inserted before their parent. Removing an environment
// also invalidates all its outstanding children and their extra storage.
static void release(Handle *owner) {
    if (owner && (owner->type==H_SERVER || owner->type==H_SESSION || owner->type==H_SVC))
        unlink_handle(owner);
    Handle **slot=&live;
    while (*slot) {
        Handle *h=*slot;
        if (!owner || h==owner || h->env==owner) {
            bool done=h==owner;
            *slot=h->next;
            HeapFree(GetProcessHeap(),0,h);
            if (done) break;
        } else slot=&h->next;
    }
}

// Explicit unload only, after the caller has stopped using the DLL.
void discard_handles(void) { release(NULL); }

typedef void *(__cdecl *Alloc)(void *,size_t);
typedef void *(__cdecl *Resize)(void *,void *,size_t);
typedef void (__cdecl *Free)(void *,void *);

static int environment(const char *fn,void **out,uint32_t mode,bool custom,
                       size_t extra,void **user,bool wide) {
    if (out) *out=NULL;
    if (user) *user=NULL;
    AcquireSRWLockExclusive(&registry);
    int rc=custom ? ERROR_STATUS : create(NULL,H_ENV,extra,user,out,wide);
    if (rc==OK) {
        WCHAR flag[2];
        DWORD n=GetEnvironmentVariableW(L"ALTORA_OCI_LOCAL_ATTACH",flag,ARRAYSIZE(flag));
        Handle *env=*out;
        env->local_attach=n==1 && flag[0]==L'1';
        n=GetEnvironmentVariableW(L"ALTORA_OCI_LOCAL_SESSION",flag,ARRAYSIZE(flag));
        env->local_session=env->local_attach && n==1 && flag[0]==L'1';
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL %s mode=%u custom=%u wide=%u extra=%u rc=%d",fn,mode,
               (unsigned)custom,(unsigned)wide,(unsigned)extra,rc);
    return rc;
}

int __cdecl OCIEnvCreate(void **out,uint32_t mode,void *ctx,Alloc alloc,Resize resize,
                         Free drop,size_t extra,void **user) {
    (void)ctx;
    return environment("OCIEnvCreate",out,mode,alloc||resize||drop,extra,user,mode&UTF16_MODE);
}
int __cdecl OCIEnvNlsCreate(void **out,uint32_t mode,void *ctx,Alloc alloc,Resize resize,
                            Free drop,size_t extra,void **user,uint16_t cs,uint16_t ncs) {
    (void)ctx; (void)ncs;
    return environment("OCIEnvNlsCreate",out,mode,alloc||resize||drop,extra,user,
                       cs==UTF16_CHARSET || (mode&UTF16_MODE));
}
int __cdecl OCIEnvInit(void **out,uint32_t mode,size_t extra,void **user) {
    return environment("OCIEnvInit",out,mode,false,extra,user,mode&UTF16_MODE);
}

int __cdecl OCIHandleAlloc(const void *parent,void **out,uint32_t type,size_t extra,void **user) {
    if (out) *out=NULL;
    if (user) *user=NULL;
    AcquireSRWLockExclusive(&registry);
    Handle *env=lookup(parent,H_ENV);
    int rc=INVALID;
    if (env) {
        switch (type) {
        case H_ERROR: case H_SVC: case H_STMT: case H_DESCRIBE:
        case H_SERVER: case H_SESSION: case H_TRANS:
            rc=create(env,type,extra,user,out,false);
            break;
        default: rc=ERROR_STATUS;
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIHandleAlloc type=%u extra=%u rc=%d",type,(unsigned)extra,rc);
    return rc;
}

int __cdecl OCIHandleFree(void *p,uint32_t type) {
    AcquireSRWLockExclusive(&registry);
    Handle *h=lookup(p,type);
    int rc=h ? OK : INVALID;
    if (h) release(h);
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIHandleFree type=%u rc=%d",type,rc);
    return rc;
}

// Called under the exclusive lock. Each operation replaces the diagnostic on
// its own error handle, even on a retry with an invalid subject.
static Handle *validate(const void *subject,uint32_t type,Handle *err) {
    if (!err) return NULL;
    err->error_code=NO_ERROR_CODE;
    Handle *h=lookup(subject,type);
    return h && h->env==err->env ? h : NULL;
}

static bool local_target(const Handle *env,const unsigned char *target,int32_t length) {
    static const char narrow[]="127.0.0.1:1/ALTORA_P0";
    static const WCHAR wide[]=L"127.0.0.1:1/ALTORA_P0";
    if (!env->local_attach || !target) return false;
    if (env->wide)
        return length==(int32_t)(sizeof(wide)-sizeof(WCHAR)) &&
               !memcmp(target,wide,sizeof(wide)-sizeof(WCHAR));
    return length==(int32_t)(sizeof(narrow)-1) && !memcmp(target,narrow,sizeof(narrow)-1);
}

int __cdecl OCIServerAttach(void *server,void *error,const unsigned char *target,
                           int32_t length,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *srv=validate(server,H_SERVER,err);
    int rc=INVALID;
    if (srv) {
        if (srv->attached) unlink_handle(srv);
        srv->attached=local_target(srv->env,target,length);
        if (!srv->attached) err->error_code=ATTACH_FAILED;
        rc=srv->attached ? OK : ERROR_STATUS;
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIServerAttach mode=%u rc=%d",mode,rc);
    return rc;
}

int __cdecl OCIServerDetach(void *server,void *error,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *srv=validate(server,H_SERVER,lookup(error,H_ERROR));
    int rc=INVALID;
    if (srv) {
        rc=ERROR_STATUS;
        if (srv->attached) {
            srv->attached=false;
            unlink_handle(srv);
            rc=OK;
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIServerDetach mode=%u rc=%d",mode,rc);
    return rc;
}

static int set_attribute(Handle *h,uint32_t attr,void *value) {
    if (!h) return INVALID;
    if (h->type==H_SESSION && (attr==ATTR_USERNAME || attr==ATTR_PASSWORD)) {
        // Accept the identifier only. Never inspect or keep value.
        return h->env->local_attach ? OK : ERROR_STATUS;
    }
    if (h->type!=H_SVC || (attr!=ATTR_SERVER && attr!=ATTR_SESSION)) return ERROR_STATUS;
    Handle *child=lookup(value,attr==ATTR_SERVER ? H_SERVER : H_SESSION);
    if (!child || child->env!=h->env) return INVALID;
    if (!h->env->local_attach) return ERROR_STATUS;
    bool active=h->session && h->session->owner==h;
    if (attr==ATTR_SERVER) {
        if (!child->attached || (active && h->server!=child)) return ERROR_STATUS;
        if (h->server && h->server!=child) clear_login(h);
        h->server=child;
    } else {
        if ((active && h->session!=child) || (child->owner && child->owner!=h))
            return ERROR_STATUS;
        h->session=child;
    }
    return OK;
}

int __cdecl OCIAttrSet(void *target,uint32_t type,void *value,uint32_t size,
                      uint32_t attr,void *error) {
    (void)size;
    AcquireSRWLockExclusive(&registry);
    Handle *h=validate(target,type,lookup(error,H_ERROR));
    int rc=set_attribute(h,attr,value);
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIAttrSet type=%u attr=%u rc=%d",type,attr,rc);
    return rc;
}

int __cdecl OCIAttrGet(const void *target,uint32_t type,void *value,uint32_t *size,
                      uint32_t attr,void *error) {
    AcquireSRWLockExclusive(&registry);
    Handle *h=validate(target,type,lookup(error,H_ERROR));
    int rc=INVALID;
    if (h) {
        rc=ERROR_STATUS;
        if (type==H_SVC && value && (attr==ATTR_SERVER || attr==ATTR_SESSION)) {
            Handle *child=attr==ATTR_SERVER ? h->server : h->session;
            if (child) {
                memcpy(value,&child,sizeof(child));
                if (size) *size=sizeof(child);
                rc=OK;
            }
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIAttrGet type=%u attr=%u rc=%d",type,attr,rc);
    return rc;
}

int __cdecl OCISessionBegin(void *service,void *error,void *session,
                           uint32_t credentials,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *svc=validate(service,H_SVC,err);
    Handle *usr=lookup(session,H_SESSION);
    int rc=INVALID;
    if (svc && usr && usr->env==svc->env) {
        rc=ERROR_STATUS;
        if (svc->server && svc->server->attached) {
            if (!svc->env->local_session) err->error_code=SESSION_UNAVAILABLE;
            else if (credentials==1 && mode==0 && !usr->owner &&
                     (!svc->session || svc->session==usr)) {
                // Exactly one active service per session. Disallow a second
                // service context which already references this user.
                bool shared=false;
                for (Handle *h=live;h;h=h->next)
                    if (h!=svc && h->session==usr) {shared=true;break;}
                if (!shared) {
                    usr->owner=svc;
                    svc->session=usr;
                    rc=OK;
                }
            }
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCISessionBegin mode=%u rc=%d",mode,rc);
    return rc;
}

int __cdecl OCISessionEnd(void *service,void *error,void *session,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *svc=validate(service,H_SVC,lookup(error,H_ERROR));
    Handle *usr=lookup(session,H_SESSION);
    int rc=INVALID;
    if (svc && usr && usr->env==svc->env) {
        rc=ERROR_STATUS;
        if (mode==0 && svc->session==usr && usr->owner==svc) {
            clear_login(svc);
            rc=OK;
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCISessionEnd mode=%u rc=%d",mode,rc);
    return rc;
}

// Capacity is in bytes even for UTF-16. Always reserve a whole terminator.
// A truncated read can be repeated with a larger buffer.
static int copy_message(unsigned char *buf,uint32_t bytes,bool wide,const char *message) {
    unsigned step=wide ? 2u : 1u;
    if (!buf || bytes<step) return ERROR_STATUS;
    size_t n=bytes/step-1, length=strlen(message);
    if (n>length) n=length;
    for (size_t i=0;i<=n;i++) {
        buf[i*step]=i==n ? 0 : (unsigned char)message[i];
        if (wide) buf[i*step+1]=0;
    }
    return n==length ? OK : ERROR_STATUS;
}

// The version describes the synthetic compatibility profile. OCIClientVersion
// reports the adapter build independently. No server connection is made.
static bool has_session(Handle *h) {
    if (h->type==H_SVC)
        return h->server && h->server->attached && h->session && h->session->owner==h;
    for (Handle *svc=live;svc;svc=svc->next)
        if (svc->type==H_SVC && svc->server==h && has_session(svc)) return true;
    return false;
}

static int server_info(const char *name,void *context,void *error,unsigned char *buf,
                       uint32_t bytes,uint8_t type,bool release,uint32_t *number) {
    static const char banner[]="AltoraDB Release 19.0.0.0.0 - OCI compatibility test";
    int rc=INVALID;
    AcquireSRWLockExclusive(&registry);
    Handle *h=validate(context,type,lookup(error,H_ERROR));
    if (h && (type==H_SVC || type==H_SERVER)) {
        rc=ERROR_STATUS;
        if (has_session(h) && buf && bytes>=(h->wide ? 2u : 1u) && (!release || number)) {
            // copy_message always terminates here. Truncation is success with info.
            rc=copy_message(buf,bytes,h->wide,banner)==OK ? OK : 1;
            if (release) *number=19u<<24;
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL %s type=%u bytes=%u rc=%d",name,(unsigned)type,bytes,rc);
    return rc;
}

int __cdecl OCIServerVersion(void *context,void *error,unsigned char *buf,
                             uint32_t bytes,uint8_t type) {
    return server_info("OCIServerVersion",context,error,buf,bytes,type,false,NULL);
}

int __cdecl OCIServerRelease(void *context,void *error,unsigned char *buf,
                             uint32_t bytes,uint8_t type,uint32_t *number) {
    return server_info("OCIServerRelease",context,error,buf,bytes,type,true,number);
}

int __cdecl OCIErrorGet(void *p,uint32_t record,unsigned char *sqlstate,int32_t *code,
                        unsigned char *buf,uint32_t bytes,uint32_t type) {
    (void)sqlstate;
    bool session_error=false;
    AcquireSRWLockShared(&registry);
    Handle *h=(type==H_ERROR || type==H_ENV) ? lookup(p,type) : NULL;
    int rc=INVALID;
    if (h) {
        if (record==0) rc=ERROR_STATUS;
        else if (record!=1 || !h->error_code) rc=OCI_NO_DATA;
        else {
            if (code) *code=h->error_code;
            session_error=h->error_code==SESSION_UNAVAILABLE;
            rc=copy_message(buf,bytes,h->wide,session_error ? session_message : attach_message);
        }
    }
    ReleaseSRWLockShared(&registry);
    if (session_error)
        trace_call("CALL OCIErrorGet type=%u record=%u bytes=%u code=2 rc=%d",type,record,bytes,rc);
    else
        trace_call("CALL OCIErrorGet type=%u record=%u bytes=%u rc=%d",type,record,bytes,rc);
    return rc;
}
