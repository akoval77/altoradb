// Win32 OCI subset for synthetic login and optional loopback queries.
// Attach and login never perform I/O or forward credentials.
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <stdint.h>
#include <stddef.h>
#include <stdbool.h>
#include <string.h>
#include <stdio.h>
#include "altora_client.h"
#include "sql-output.h"
#include "sql-exact.h"
#include "sql-number-input.h"
#include "sql-shape.h"
#include "sql-charset.h"
#include "local-blocks.h"

void trace_call(const char *format, ...) __attribute__((format(printf,1,2)));

enum { OK=0, ERROR_STATUS=-1, INVALID=-2, OCI_NO_DATA=100 };
enum { H_ENV=1, H_ERROR=2, H_SVC=3, H_STMT=4, H_BIND=5, H_DEFINE=6,
       H_DESCRIBE=7, H_SERVER=8, H_SESSION=9, H_TRANS=10, D_PARAM=53, D_ROWID=54 };
enum { FETCH_NEXT=2, NATIVE_SYNTAX=1, OCI_DESCRIBE_ONLY=16 };
enum { ATTR_DATA_SIZE=1, ATTR_DATA_TYPE=2, ATTR_NAME=4, ATTR_PRECISION=5,
       ATTR_SCALE=6, ATTR_IS_NULL=7, ATTR_ROW_COUNT=9,
       ATTR_PREFETCH_ROWS=11, ATTR_PREFETCH_MEMORY=13, ATTR_PARAM_COUNT=18,
       ATTR_ROWID=19, ATTR_STMT_TYPE=24, ATTR_CHARSET_ID=31, ATTR_CHARSET_FORM=32,
       ATTR_BIND_COUNT=190, ATTR_ROWS_FETCHED=197, ATTR_CHAR_SIZE=286 };
enum { UTF16_MODE=0x4000, UTF16_CHARSET=1000 };
enum { ATTR_SERVER=6, ATTR_SESSION=7, ATTR_USERNAME=22, ATTR_PASSWORD=23 };
enum { NO_ERROR_CODE=0, ATTACH_FAILED=1, SESSION_UNAVAILABLE=2,
       UNSUPPORTED=3, BAD_STATE=4, BAD_BIND=5, BAD_DEFINE=6, QUERY_FAILED=7,
       OUT_OF_RANGE=8, OUT_OF_MEMORY=9, BLOCK_BIND=10 };
static const char attach_message[]="ALT-00001: Welcome to AltoraDB. Server is not running.";
static const char session_message[]="ALT-00002: AltoraDB local attach succeeded. Sessions are not available.";

// A fresh object per successful network login. SVC and each attached
// Query own one reference, including while queued for disposal. Only the
// channel lock protects the connection. Never take it under registry.
typedef struct Login {
    struct Login *next;
    LONG refs;
    SRWLOCK channel;
    AltoraConnection *connection;
    void *volatile break_source; // Published once, stable until the last drop_login.
    uint16_t port;
    uint8_t protocol;
    uint32_t extensions;
} Login;

typedef struct Query {
    struct Query *next;
    Login *login;
    AltoraClient *client;
    // D/T retain SQL until retire. Plans keep it only for ambiguous Prepare.
    SqlDirect direct;
    unsigned char *pending_sql;
    uint32_t sql_bytes;
    AltoraMeta meta;
    struct Handle *binds[32],*defines[32];
    uint32_t total,fetched;
    uint32_t prefetch_rows,prefetch_memory;
    uint16_t stmt_type;
    bool executed,eof;
} Query;

typedef struct Handle {
    struct Handle *next, *env, *server, *session;
    uint32_t type;
    // SESSION and prepared STMT refer to their active SVC. PARAM, BIND
    // and DEFINE belong to a statement and expire on reprepare.
    struct Handle *owner,*parent;
    Login *login; // H_SVC only
    Query *query;
    Buffer buffer;
    uint32_t id,execution,name_bytes,pending;
    AltoraColumn column;
    uint8_t protocol;
    uint32_t extensions;
    uint16_t port;
    bool wide, local_attach, local_session, attached, test_user, busy;
    uint8_t error_code;
    AltoraReason reason;
    uint32_t diagnostic_stmt;
} Handle;

#include "sql-block.h"

// Validate by registry membership before accessing foreign handle values.
// Hold the registry lock across validation and use, including parent teardown.
static SRWLOCK registry=SRWLOCK_INIT;
static Handle *live;
static uint32_t session_id,statement_id;
static Query *retired;
static Login *retired_logins;
// Win32 BIND and DEFINE values are opaque, never dereferenced. Odd values cannot
// alias a HeapAlloc address. Do not recycle a value on reprepare or close.
// Exhaustion fails allocation rather than reviving an old column.
static uintptr_t next_buffer=0x10001;

static void *external_handle(Handle *h) {
    return h->type==H_DEFINE || h->type==H_BIND ? (void *)(uintptr_t)h->id : (void *)h;
}

static void forget_sql(Query *q) {
    if (!q->pending_sql) return;
    SecureZeroMemory(q->pending_sql,q->sql_bytes);
    HeapFree(GetProcessHeap(),0,q->pending_sql);
    q->pending_sql=NULL;
    q->sql_bytes=0;
}

// Queue under the lock. Dispose after unlocking, including when a service
// loses several prepared statements at once.
static void retire(Handle *stmt) {
    if (stmt->query) {
        // Wipe stored SQL before any deferred network cleanup can block.
        forget_sql(stmt->query);
        stmt->query->next=retired;
        retired=stmt->query;
        stmt->query=NULL;
    }
    stmt->owner=NULL;
}

static void retire_login(Handle *svc) {
    if (!svc->login) return;
    svc->login->next=retired_logins;
    retired_logins=svc->login;
    svc->login=NULL;
}

static void drop_login(Login *login,bool unload) {
    if (!login || InterlockedDecrement(&login->refs)) return;
    // No remaining caller can touch this channel, even if End raced
    // with an earlier Free(STMT) that was still sending R.
    if (login->connection) {
        if (unload) altora_forget_control(login->connection);
        else altora_disconnect(login->connection);
    }
    HeapFree(GetProcessHeap(),0,login);
}

static void dispose(Query *list,Login *logins,bool unload) {
    while (list) {
        Query *next=list->next;
        // Winsock must not be called under loader lock. Applications must
        // free the environment before unloading a connected adapter.
        if (!unload && list->client) {
            AcquireSRWLockExclusive(&list->login->channel);
            altora_close(list->client);
            ReleaseSRWLockExclusive(&list->login->channel);
        }
        drop_login(list->login,unload);
        HeapFree(GetProcessHeap(),0,list);
        list=next;
    }
    while (logins) {
        Login *next=logins->next;
        drop_login(logins,unload);
        logins=next;
    }
}

static void unlock(void) {
    Query *list=retired;
    Login *logins=retired_logins;
    retired=NULL;
    retired_logins=NULL;
    ReleaseSRWLockExclusive(&registry);
    dispose(list,logins,false);
}

static int fail(Handle *err,uint8_t code) {
    err->error_code=code;
    return ERROR_STATUS;
}

static void reset_query(Handle *stmt) {
    Handle **slot=&live;
    while (*slot && *slot!=stmt) {
        Handle *h=*slot;
        if (h->parent==stmt) {
            *slot=h->next;
            HeapFree(GetProcessHeap(),0,h);
        } else slot=&h->next;
    }
    retire(stmt);
}

static Handle *lookup(const void *p,uint32_t type) {
    for (Handle *h=live;h;h=h->next)
        if (h->type==type && external_handle(h)==p) return h;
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

// A description without an owner belongs to the current set of logins.
// Any change to that set requires another Prepare.
static void invalidate_queries(Handle *env,Handle *ending) {
    for (Handle *h=live;h;h=h->next)
        if (h->type==H_STMT && h->env==env && h->query &&
            (!h->owner || h->owner==ending)) reset_query(h);
}

// All state transitions run under the registry lock. Binding a SESSION
// before login (as the IDE does) does not by itself create an active login.
static void clear_login(Handle *svc) {
    if (svc->session && svc->session->owner==svc) {
        invalidate_queries(svc->env,svc);
        retire_login(svc);
        svc->session->owner=NULL;
        svc->id=0;
    }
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
        if (!owner || h==owner || h->env==owner || h->parent==owner) {
            bool done=h==owner;
            if (h->type==H_STMT) retire(h);
            if (h->type==H_SVC) retire_login(h); // ENV teardown bypasses unlink_handle.
            *slot=h->next;
            HeapFree(GetProcessHeap(),0,h);
            if (done) break;
        } else slot=&h->next;
    }
}

// Explicit unload only, after the caller has stopped using the DLL.
void discard_handles(void) {
    release(NULL);
    dispose(retired,retired_logins,true);
    retired=NULL;
    retired_logins=NULL;
}

typedef void *(__cdecl *Alloc)(void *,size_t);
typedef void *(__cdecl *Resize)(void *,void *,size_t);
typedef void (__cdecl *Free)(void *,void *);

static bool read_extensions(uint8_t version,uint32_t *extensions) {
    WCHAR text[5];
    SetLastError(ERROR_SUCCESS);
    DWORD n=GetEnvironmentVariableW(L"ALTORA_OCI_EXTENSIONS",text,ARRAYSIZE(text));
    if (!n && GetLastError()==ERROR_ENVVAR_NOT_FOUND) {
        *extensions=version==11 ? ALTORA_DATE_FILTER : 0;
        return true;
    }
    if (version!=11 || !n || n>=ARRAYSIZE(text)) return false;
    if (!wcscmp(text,L"0")) *extensions=0;
    else if (!wcscmp(text,L"512")) *extensions=ALTORA_DATE_FILTER;
    else if (!wcscmp(text,L"1024")) *extensions=ALTORA_NUMBER_FILTER;
    else if (!wcscmp(text,L"1536")) *extensions=ALTORA_DATE_FILTER | ALTORA_NUMBER_FILTER;
    else return false;
    return true;
}

static int environment(const char *fn,void **out,uint32_t mode,bool custom,
                       size_t extra,void **user,bool wide) {
    if (out) *out=NULL;
    if (user) *user=NULL;
    AcquireSRWLockExclusive(&registry);
    // Pin the protocol for the entire ENV, including temporary descriptions.
    WCHAR protocol[3];
    SetLastError(ERROR_SUCCESS);
    DWORD length=GetEnvironmentVariableW(L"ALTORA_OCI_PROTOCOL",protocol,ARRAYSIZE(protocol));
    bool missing=!length && GetLastError()==ERROR_ENVVAR_NOT_FOUND;
    uint8_t version=0;
    if (missing) version=6;
    else if (length==1 && protocol[0]>=L'6' && protocol[0]<=L'9') version=protocol[0]-L'0';
    else if (length==2 && protocol[0]==L'1' && (protocol[1]==L'0' || protocol[1]==L'1'))
        version=10+(protocol[1]-L'0');
    uint32_t extensions;
    int rc=custom || !version || !read_extensions(version,&extensions)
           ? ERROR_STATUS : create(NULL,H_ENV,extra,user,out,wide);
    if (rc==OK) {
        WCHAR flag[2];
        DWORD n=GetEnvironmentVariableW(L"ALTORA_OCI_LOCAL_ATTACH",flag,ARRAYSIZE(flag));
        Handle *env=*out;
        env->protocol=version;
        env->extensions=extensions;
        env->local_attach=n==1 && flag[0]==L'1';
        n=GetEnvironmentVariableW(L"ALTORA_OCI_LOCAL_SESSION",flag,ARRAYSIZE(flag));
        env->local_session=env->local_attach && n==1 && flag[0]==L'1';
        if (env->local_session) env->port=altora_port();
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

static bool descriptor_type(uint32_t type) {
    return type==D_PARAM || type==D_ROWID;
}

int __cdecl OCIHandleFree(void *p,uint32_t type) {
    AcquireSRWLockExclusive(&registry);
    Handle *h=lookup(p,type);
    int rc=INVALID;
    if (h && !descriptor_type(type) && type!=H_BIND && type!=H_DEFINE) {
        rc=ERROR_STATUS;
        if (!h->busy && (!h->env->pending || type==H_ERROR || type==H_STMT)) {
            release(h);
            rc=OK;
        }
    }
    unlock();
    trace_call("CALL OCIHandleFree type=%u rc=%d",type,rc);
    return rc;
}

// Called under the exclusive lock. Each operation replaces the diagnostic on
// its own error handle, even on a retry with an invalid subject.
static Handle *validate(const void *subject,uint32_t type,Handle *err) {
    if (!err || err->busy) return NULL;
    err->error_code=NO_ERROR_CODE;
    err->reason=AR_OK;
    err->diagnostic_stmt=0;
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
    if (srv && srv->env->port && mode) rc=fail(err,UNSUPPORTED);
    else if (srv && srv->env->pending) rc=fail(err,BAD_STATE);
    else if (srv) {
        if (srv->attached) unlink_handle(srv);
        srv->attached=local_target(srv->env,target,length);
        if (!srv->attached) err->error_code=ATTACH_FAILED;
        rc=srv->attached ? OK : ERROR_STATUS;
    }
    unlock();
    trace_call("CALL OCIServerAttach mode=%u rc=%d",mode,rc);
    return rc;
}

int __cdecl OCIServerDetach(void *server,void *error,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *srv=validate(server,H_SERVER,err);
    int rc=INVALID;
    if (srv && srv->env->port && mode) rc=fail(err,UNSUPPORTED);
    else if (srv && srv->env->pending) rc=fail(err,BAD_STATE);
    else if (srv) {
        rc=ERROR_STATUS;
        if (srv->attached) {
            srv->attached=false;
            unlink_handle(srv);
            rc=OK;
        } else if (srv->env->port) fail(err,BAD_STATE);
    }
    unlock();
    trace_call("CALL OCIServerDetach mode=%u rc=%d",mode,rc);
    return rc;
}

// User and bind names are ASCII. The UTF-16 profile uses byte lengths.
static bool ascii_text(const unsigned char *text,uint32_t bytes,bool wide,char *dest) {
    if (!text || !bytes || (wide && bytes%2)) return false;
    for (uint32_t i=0;i<bytes;i+=wide ? 2 : 1) {
        if (!text[i] || text[i]>127 || (wide && text[i+1])) return false;
        *dest++=(char)text[i];
    }
    *dest=0;
    return true;
}

static int set_attribute(Handle *h,uint32_t attr,void *value,uint32_t size) {
    if (!h) return INVALID;
    if (h->type==H_SESSION && (attr==ATTR_USERNAME || attr==ATTR_PASSWORD)) {
        // Offline mode never dereferences credentials. With a port, remember
        // only whether the synthetic identifier matched. Never read a password.
        if (attr==ATTR_USERNAME && h->env->port) {
            char user[7];
            if (h->owner) return ERROR_STATUS;
            h->test_user=size==(h->wide ? 12u : 6u) &&
                ascii_text(value,size,h->wide,user) && !_stricmp(user,"altora");
            return h->test_user ? OK : ERROR_STATUS;
        }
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
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *h=validate(target,type,err);
    int rc;
    if (h && type==H_STMT && (attr==ATTR_PREFETCH_ROWS || attr==ATTR_PREFETCH_MEMORY)) {
        // Write-only ub4 hints. Never allocate or change fetch size based on them.
        Query *q=h->query;
        if (!q || h->busy) rc=fail(err,BAD_STATE);
        else if (!value || (size && size!=sizeof(uint32_t))) rc=fail(err,UNSUPPORTED);
        else {
            uint32_t *hint=attr==ATTR_PREFETCH_ROWS ? &q->prefetch_rows : &q->prefetch_memory;
            memcpy(hint,value,sizeof(*hint));
            rc=OK;
        }
    } else {
        rc=set_attribute(h,attr,value,size);
        if (rc==ERROR_STATUS && (type==H_STMT || descriptor_type(type) || h->env->port))
            fail(err,UNSUPPORTED);
    }
    unlock();
    trace_call("CALL OCIAttrSet type=%u attr=%u rc=%d",type,attr,rc);
    return rc;
}

typedef struct { uint32_t session,stmt,execution; } Event;

static Event event(Handle *stmt) {
    return (Event){stmt && stmt->owner ? stmt->owner->id : 0,
                   stmt ? stmt->id : 0,stmt ? stmt->execution : 0};
}

static int finish_call(const char *name,Handle *stmt,uint32_t rows,int rc) {
    Event e=event(stmt);
    unlock();
    trace_call("CALL %s session=%u stmt=%u exec=%u rows=%u rc=%d",name,
               e.session,e.stmt,e.execution,rows,rc);
    return rc;
}

static int get_attribute(Handle *h,void *value,uint32_t *size,uint32_t attr,Handle *err) {
    if (!value) return fail(err,UNSUPPORTED);
    uint32_t number=0,bytes=0;
    if (h->type==H_SVC && (attr==ATTR_SERVER || attr==ATTR_SESSION)) {
        Handle *child=attr==ATTR_SERVER ? h->server : h->session;
        if (!child) return h->env->port ? fail(err,BAD_STATE) : ERROR_STATUS;
        memcpy(value,&child,sizeof(child));
        if (size) *size=sizeof(child);
        return OK;
    }
    if (h->type==H_STMT) {
        Query *q=h->query;
        if (h->busy) return fail(err,BAD_STATE);
        bytes=sizeof(uint32_t);
        if (attr==ATTR_ROW_COUNT) number=q ? q->total : 0;
        else if (attr==ATTR_ROWS_FETCHED) number=q ? q->fetched : 0;
        else if (!q) return fail(err,BAD_STATE);
        else if (attr==ATTR_ROWID) {
            // Oracle 11.2 x86 reports the size but no ROWID for ordinary SELECT.
            // A short final batch still has rows even though Fetch returned 100.
            Handle *rid=lookup(value,D_ROWID);
            if (!rid || rid->env!=h->env || q->meta.kind!=ALTORA_SELECT || !q->executed || !q->fetched)
                return fail(err,UNSUPPORTED);
            if (size) *size=16;
            return OCI_NO_DATA;
        }
        else if (attr==ATTR_PARAM_COUNT) number=q->meta.ncols;
        else if (attr==ATTR_BIND_COUNT) number=q->meta.nparams;
        else if (attr==ATTR_STMT_TYPE) { number=q->stmt_type; bytes=sizeof(q->stmt_type); }
        else return fail(err,UNSUPPORTED);
    } else if (h->type==D_PARAM) {
        if (!h->parent) return fail(err,BAD_STATE);
        // UTF-8 byte width bounds the client character capacity. UTF-16
        // buffers need at most twice this many bytes, including surrogates.
        const AltoraColumn *d=&h->column;
        uint32_t width=d->tag==ALTORA_TEXT ? d->wire_bytes : 0;
        switch (attr) {
        case ATTR_NAME: {
            void *name=h+1;
            memcpy(value,&name,sizeof(name));
            if (size) *size=h->name_bytes;
            return OK;
        }
        case ATTR_DATA_SIZE: number=width ? width*(h->wide ? 2 : 1) : d->tag==ALTORA_DATE ? 7 : 22; bytes=2; break;
        case ATTR_DATA_TYPE: number=width ? SQLT_CHR : d->tag==ALTORA_DATE ? SQLT_DAT : SQLT_NUM; bytes=2; break;
        case ATTR_PRECISION: number=d->precision; bytes=2; break;
        case ATTR_CHAR_SIZE: number=width; bytes=2; break;
        case ATTR_CHARSET_ID:
            number=width ? (h->wide ? UTF16_CHARSET : PROFILE_CHARSET) : 0;
            bytes=2;
            break;
        case ATTR_IS_NULL: number=d->nullability ? d->nullability==2 : width!=0; bytes=1; break;
        case ATTR_CHARSET_FORM: number=width!=0; bytes=1; break;
        case ATTR_SCALE: number=d->scale; bytes=1; break;
        default: return fail(err,UNSUPPORTED);
        }
    } else return fail(err,UNSUPPORTED);
    // This adapter is specific to little-endian x86.
    memcpy(value,&number,bytes);
    if (size) *size=bytes;
    return OK;
}

int __cdecl OCIAttrGet(const void *target,uint32_t type,void *value,uint32_t *size,
                      uint32_t attr,void *error) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *h=validate(target,type,err);
    int rc=h ? get_attribute(h,value,size,attr,err) : INVALID;
    Event e=event(h && type==D_PARAM ? h->parent : h);
    ReleaseSRWLockExclusive(&registry);
    if (type==H_STMT || type==D_PARAM)
        trace_call("CALL OCIAttrGet type=%u attr=%u session=%u stmt=%u exec=%u rows=0 rc=%d",
                   type,attr,e.session,e.stmt,e.execution,rc);
    else trace_call("CALL OCIAttrGet type=%u attr=%u rc=%d",type,attr,rc);
    return rc;
}

int __cdecl OCIDescriptorAlloc(const void *parent,void **out,uint32_t type,size_t extra,void **user) {
    if (out) *out=NULL;
    if (user) *user=NULL;
    AcquireSRWLockExclusive(&registry);
    Handle *env=lookup(parent,H_ENV);
    int rc=INVALID;
    if (env) {
        env->error_code=NO_ERROR_CODE;
        if (!descriptor_type(type)) rc=fail(env,UNSUPPORTED);
        else {
            rc=create(env,type,extra,user,out,false);
            if (rc!=OK) fail(env,OUT_OF_MEMORY);
        }
    }
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIDescriptorAlloc type=%u rc=%d",type,rc);
    return rc;
}

int __cdecl OCIDescriptorFree(void *descriptor,uint32_t type) {
    AcquireSRWLockExclusive(&registry);
    Handle *h=descriptor_type(type) ? lookup(descriptor,type) : NULL;
    int rc=h ? OK : INVALID;
    if (h) release(h);
    ReleaseSRWLockExclusive(&registry);
    trace_call("CALL OCIDescriptorFree type=%u rc=%d",type,rc);
    return rc;
}

static int start_login(Handle *svc,Handle *usr,Handle *err) {
    if (svc->env->port) {
        if (svc->env->pending) return fail(err,BAD_STATE);
        Login *login=HeapAlloc(GetProcessHeap(),HEAP_ZERO_MEMORY,sizeof(*login));
        if (!login) return fail(err,OUT_OF_MEMORY);
        InitializeSRWLock(&login->channel);
        login->refs=1;
        login->port=svc->env->port;
        login->protocol=svc->env->protocol;
        login->extensions=svc->env->extensions;
        svc->login=login;
        invalidate_queries(svc->env,NULL);
    }
    usr->owner=svc;
    svc->session=usr;
    svc->id=++session_id;
    return OK;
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
        if (svc->env->port && (credentials!=1 || mode)) fail(err,UNSUPPORTED);
        else if (svc->env->port && !usr->test_user) fail(err,BAD_STATE);
        else if (svc->server && svc->server->attached) {
            if (!svc->env->local_session) err->error_code=SESSION_UNAVAILABLE;
            else if (credentials==1 && mode==0 && !usr->owner &&
                     (!svc->session || svc->session==usr)) {
                // Exactly one active service per session. Disallow a second
                // service context which already references this user.
                bool shared=false;
                for (Handle *h=live;h;h=h->next)
                    if (h!=svc && h->session==usr) {shared=true;break;}
                if (!shared) rc=start_login(svc,usr,err);
            }
        }
    }
    bool network=svc && svc->env->port;
    uint32_t id=svc ? svc->id : 0;
    if (network && rc==ERROR_STATUS && !err->error_code) fail(err,BAD_STATE);
    unlock();
    if (network) trace_call("CALL OCISessionBegin mode=%u session=%u rc=%d",mode,id,rc);
    else trace_call("CALL OCISessionBegin mode=%u rc=%d",mode,rc);
    return rc;
}

int __cdecl OCISessionEnd(void *service,void *error,void *session,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *svc=validate(service,H_SVC,err);
    Handle *usr=lookup(session,H_SESSION);
    int rc=INVALID;
    bool network=svc && svc->env->port;
    uint32_t id=svc ? svc->id : 0;
    if (svc && usr && usr->env==svc->env) {
        rc=ERROR_STATUS;
        if (network && mode) fail(err,UNSUPPORTED);
        else if (!svc->env->pending && mode==0 && svc->session==usr && usr->owner==svc) {
            clear_login(svc);
            rc=OK;
        } else if (network) fail(err,BAD_STATE);
    }
    unlock();
    if (network) trace_call("CALL OCISessionEnd mode=%u session=%u rc=%d",mode,id,rc);
    else trace_call("CALL OCISessionEnd mode=%u rc=%d",mode,rc);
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

// A SERVER may be shared. Never pick a login by list order or by which
// service happens to be executing right now.
static Login *break_login(Handle *h) {
    if (h->type==H_SVC) return has_session(h) ? h->login : NULL;
    Handle *owner=NULL;
    for (Handle *svc=live;svc;svc=svc->next) {
        if (svc->type!=H_SVC || svc->server!=h || !has_session(svc)) continue;
        if (owner) return NULL;
        owner=svc;
    }
    return owner ? owner->login : NULL;
}

int __cdecl OCIBreak(void *context,void *error) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *h=validate(context,H_SVC,err);
    if (!h) h=validate(context,H_SERVER,err);
    Login *login=h ? break_login(h) : NULL;
    int rc=INVALID;
    Login *held=NULL;
    if (login) {
        AltoraConnection *source=InterlockedCompareExchangePointer(&login->break_source,NULL,NULL);
        AltoraBreak copy;
        AltoraReason reason=altora_break_snapshot(source,&copy);
        if (!reason) {
            // Pin the exact login and the error handle before dropping registry.
            // The snapshot lock is already released. K never takes channel.
            held=login;
            InterlockedIncrement(&held->refs);
            err->busy=true;
            ++err->env->pending;
            unlock();
            reason=altora_break_send(source,&copy);
            AcquireSRWLockExclusive(&registry);
            --err->env->pending;
            err->busy=false;
        }
        err->reason=reason;
        rc=reason ? fail(err,QUERY_FAILED) : OK;
    } else if (h) rc=fail(err,BAD_STATE);
    unlock();
    drop_login(held,false);
    trace_call("CALL OCIBreak rc=%d",rc);
    return rc;
}

static int server_info(const char *name,void *context,void *error,unsigned char *buf,
                       uint32_t bytes,uint8_t type,bool release,uint32_t *number) {
    static const char banner[]="AltoraDB Release 19.0.0.0.0 - OCI compatibility test";
    int rc=INVALID;
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *h=validate(context,type,err);
    if (h && (type==H_SVC || type==H_SERVER)) {
        rc=ERROR_STATUS;
        if (has_session(h) && buf && bytes>=(h->wide ? 2u : 1u) && (!release || number)) {
            // copy_message always terminates here. Truncation is success with info.
            rc=copy_message(buf,bytes,h->wide,banner)==OK ? OK : 1;
            if (release) *number=19u<<24;
        } else if (h->env->port) fail(err,BAD_STATE);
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
    static const char *const messages[]={NULL,attach_message,session_message,
        "ALT-00003: Unsupported OCI operation or argument.",
        "ALT-00004: Invalid or busy statement, session or loopback configuration.",
        "ALT-00005: Missing or invalid input bind.",
        "ALT-00006: Missing or unsupported output definition.",
        "ALT-00007: Query failed.",
        "ALT-00008: Result exceeds the output range or buffer size.",
        "ALT-00009: Allocation failed.",
        "ALT-00010: Missing or invalid scalar block bind."};
    unsigned diagnostic=0;
    AcquireSRWLockShared(&registry);
    Handle *h=(type==H_ERROR || type==H_ENV) ? lookup(p,type) : NULL;
    int rc=INVALID;
    if (h) {
        if (record==0) rc=ERROR_STATUS;
        else if (record!=1 || !h->error_code) rc=OCI_NO_DATA;
        else {
            if (code) *code=h->error_code;
            diagnostic=h->error_code;
            char detail[128];
            const char *message=messages[diagnostic];
            if (diagnostic==QUERY_FAILED && h->reason) {
                if (h->reason==AR_SYNTAX && h->diagnostic_stmt)
                    snprintf(detail,sizeof(detail),"%s %s [stmt=%u]",message,
                             altora_reason(h->reason),(unsigned)h->diagnostic_stmt);
                else
                    snprintf(detail,sizeof(detail),"%s %s",message,altora_reason(h->reason));
                message=detail;
            }
            rc=copy_message(buf,bytes,h->wide,message);
        }
    }
    ReleaseSRWLockShared(&registry);
    if (diagnostic>=SESSION_UNAVAILABLE)
        trace_call("CALL OCIErrorGet type=%u record=%u bytes=%u code=%u rc=%d",type,record,bytes,diagnostic,rc);
    else
        trace_call("CALL OCIErrorGet type=%u record=%u bytes=%u rc=%d",type,record,bytes,rc);
    return rc;
}

// Pin only the statement, its error handle and the enclosing login lifetime
// while Winsock may block. Other logins can make progress independently.
static void begin_io(Handle *stmt,Handle *err) {
    if (stmt) stmt->busy=true;
    err->busy=true;
    ++err->env->pending;
    unlock();
}

static int end_io(Handle *stmt,Handle *err,AltoraReason reason) {
    AcquireSRWLockExclusive(&registry);
    --err->env->pending;
    if (stmt) stmt->busy=false;
    err->busy=false;
    err->reason=reason;
    return reason ? fail(err,QUERY_FAILED) : OK;
}

static bool is_dml(uint32_t kind) {
    return kind==ALTORA_INSERT || kind==ALTORA_UPDATE || kind==ALTORA_DELETE;
}

// OCI_ATTR_STMT_TYPE has its own numbering, independent of wire v6.
static uint16_t statement_type(const Query *q,const SqlShape *shape) {
    switch (q->direct) {
        case SD_CREATE_TABLE: return 5;
        case SD_DROP_TABLE: return 6;
        case SD_COMMIT: return 21;
        case SD_ROLLBACK: return 17;
        case SD_SAVEPOINT: return 0; // OCI_STMT_UNKNOWN
        case SD_NONE: break;
    }
    switch (q->meta.kind) {
        case ALTORA_SELECT: return 1;
        case ALTORA_UPDATE: return 2;
        case ALTORA_DELETE: return 3;
        case ALTORA_INSERT: return 4;
        case ALTORA_BLOCK: return shape->block==SBL_DECLARE ? 9 : 8;
        default: return 0;
    }
}

static AltoraReason connect_protocol(AltoraConnection **out,uint16_t port,uint8_t protocol,
                                     uint32_t extensions) {
    switch (protocol) {
    case 6: return altora_connect_v6(out,port);
    case 7: return altora_connect_v7(out,port);
    case 8: return altora_connect_v8(out,port);
    case 9: return altora_connect_v9(out,port);
    case 10: return altora_connect_v10(out,port);
    case 11: return altora_connect_v11_extensions(out,port,extensions);
    default: return AR_VERSION;
    }
}

// The caller holds login->channel. A poisoned connection is retained so
// that later operations fail closed until a new OCISessionBegin.
static AltoraReason ensure_connection(Login *login) {
    if (!login->connection) {
        AltoraReason reason=connect_protocol(&login->connection,login->port,login->protocol,login->extensions);
        if (reason) return reason;
        InterlockedExchangePointer(&login->break_source,login->connection);
    }
    return AR_OK;
}

static AltoraReason prepare_plan(Login *login,AltoraClient **client,AltoraMeta *meta,
                                 const unsigned char *sql,uint32_t bytes) {
    AltoraReason reason=ensure_connection(login);
    if (reason) return reason;
    return altora_prepare_on(client,login->connection,sql,bytes,meta);
}

static AltoraReason direct_sql(Login *login,SqlDirect command,const unsigned char *sql,uint32_t bytes) {
    AltoraReason reason=ensure_connection(login);
    if (reason) return reason;
    if (command==SD_CREATE_TABLE || command==SD_DROP_TABLE)
        return altora_ddl(login->connection,sql,bytes);
    return altora_transaction(login->connection,sql,bytes);
}

// No service was supplied and several are active. This temporary session
// can only describe the statement, never execute it.
static AltoraReason temporary_description(Query *q,const Handle *env,const unsigned char *sql,uint32_t bytes) {
    AltoraConnection *connection;
    AltoraReason reason=connect_protocol(&connection,env->port,env->protocol,env->extensions);
    if (reason) return reason;
    AltoraClient *client;
    reason=altora_prepare_on(&client,connection,sql,bytes,&q->meta);
    altora_close(client);
    AltoraReason closed=altora_disconnect(connection);
    if (reason) return reason;
    if (closed) return closed;
    q->pending_sql=HeapAlloc(GetProcessHeap(),0,bytes);
    if (!q->pending_sql) return AR_MEMORY;
    memcpy(q->pending_sql,sql,bytes);
    q->sql_bytes=bytes;
    return AR_OK;
}

static void attach_query(Query *q,Login *login) {
    InterlockedIncrement(&login->refs);
    q->login=login;
}

static int prepare_query(Handle *stmt,Handle *err,const unsigned char *sql,
                         uint32_t bytes,uint32_t syntax,uint32_t mode,SqlShape *shape) {
    if (stmt->busy) return fail(err,BAD_STATE);
    reset_query(stmt);
    stmt->id=++statement_id;
    stmt->execution=0;
    Handle *env=stmt->env;
    if (!env->port) return fail(err,BAD_STATE);
    // OCIStmtPrepare has no service argument. Record a unique active
    // service now, or resolve ambiguity at the first valid execute.
    unsigned active=0;
    for (Handle *h=live;h;h=h->next) {
        if (h->type==H_SVC && h->env==env && has_session(h))
            stmt->owner=++active==1 ? h : NULL;
    }
    if (!active) return fail(err,BAD_STATE);
    unsigned unit=stmt->wide ? 2 : 1;
    if (syntax!=NATIVE_SYNTAX || mode || !sql || !bytes || bytes>65536*unit)
        return fail(err,UNSUPPORTED);
    char *text=HeapAlloc(GetProcessHeap(),0,SQL_MAX_UTF8+1);
    if (!text) return fail(err,OUT_OF_MEMORY);
    int length=sql_utf8(sql,bytes,stmt->wide,text);
    if (length<=0) {
        SecureZeroMemory(text,SQL_MAX_UTF8+1);
        HeapFree(GetProcessHeap(),0,text);
        return fail(err,length<0 ? OUT_OF_MEMORY : UNSUPPORTED);
    }
    Query *q=HeapAlloc(GetProcessHeap(),HEAP_ZERO_MEMORY,sizeof(*q));
    int rc;
    if (q) {
        Login *login=stmt->owner ? stmt->owner->login : NULL;
        begin_io(stmt,err);
        *shape=sql_shape(text,length);
        AltoraReason reason=AR_OK;
        if (shape->direct) {
            q->direct=shape->direct;
            q->pending_sql=(unsigned char *)text;
            q->sql_bytes=length;
            text=NULL;
        } else if (login) {
            AcquireSRWLockExclusive(&login->channel);
            reason=prepare_plan(login,&q->client,&q->meta,(unsigned char *)text,length);
            ReleaseSRWLockExclusive(&login->channel);
        } else reason=temporary_description(q,env,(unsigned char *)text,length);
        rc=end_io(stmt,err,reason);
        // Snapshot the ID under the registry lock. The statement may be
        // reused or freed before the caller retrieves this diagnostic.
        if (reason==AR_SYNTAX) {
            err->diagnostic_stmt=stmt->id;
            if (shape->kind==SK_PLSQL) capture_block(stmt->id,text,length);
        }
        if (rc==OK) {
            q->stmt_type=statement_type(q,shape);
            if (login) attach_query(q,login);
            stmt->query=q;
        } else HeapFree(GetProcessHeap(),0,q);
    } else rc=fail(err,OUT_OF_MEMORY);
    if (text) {
        SecureZeroMemory(text,length);
        HeapFree(GetProcessHeap(),0,text);
    }
    return rc;
}

// Preserve the original trace format outside the opt-in loopback profile.
// A rejected call may have only one valid handle.
static bool trace_details(void *statement,Handle *err) {
    Handle *h=err ? err : lookup(statement,H_STMT);
    return h && h->env->port;
}

static AltoraReason statement_reason(Handle *stmt,Handle *err) {
    if (!stmt) return AR_INVALID_HANDLE;
    switch (err->error_code) {
        case NO_ERROR_CODE: return AR_OK;
        case QUERY_FAILED: return err->reason;
        case OUT_OF_MEMORY: return AR_MEMORY;
        case UNSUPPORTED: return AR_UNSUPPORTED;
        case BAD_BIND: case BLOCK_BIND: return AR_INPUT;
        case OUT_OF_RANGE: return AR_NUMERIC_OVERFLOW;
        default: return AR_BAD_STATE;
    }
}

int __cdecl OCIStmtPrepare(void *statement,void *error,const unsigned char *sql,
                          uint32_t bytes,uint32_t syntax,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *stmt=validate(statement,H_STMT,err);
    SqlShape shape={0};
    int rc=stmt ? prepare_query(stmt,err,sql,bytes,syntax,mode,&shape) : INVALID;
    // Failed prepares leave no service pointer that could outlive its handle.
    Event e=event(stmt);
    bool details=trace_details(statement,err);
    unsigned reason=statement_reason(stmt,err);
    if (stmt && !stmt->query && !stmt->busy) stmt->owner=NULL;
    unlock();
    if (details && shape.kind==SK_PLSQL)
        trace_call("CALL OCIStmtPrepare session=%u stmt=%u exec=%u rows=0 "
                   "kind=%u obj=%u func=%u block=%u action=%u routine=%u binds=%u features=%u reason=%u rc=%d",
                   e.session,e.stmt,e.execution,shape.kind,shape.obj,shape.func,
                   shape.block,shape.action,shape.routine,shape.binds,shape.features,reason,rc);
    else if (details)
        trace_call("CALL OCIStmtPrepare session=%u stmt=%u exec=%u rows=0 "
                   "kind=%u obj=%u func=%u reason=%u rc=%d",
                   e.session,e.stmt,e.execution,shape.kind,shape.obj,shape.func,reason,rc);
    else
        trace_call("CALL OCIStmtPrepare session=%u stmt=%u exec=%u rows=0 rc=%d",
                   e.session,e.stmt,e.execution,rc);
    return rc;
}

int __cdecl OCIParamGet(const void *statement,uint32_t type,void *error,void **out,uint32_t pos) {
    if (out) *out=NULL;
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *stmt=validate(statement,H_STMT,err);
    int rc=INVALID;
    if (stmt && type==H_STMT) {
        Query *q=stmt->query;
        if (!q || stmt->busy) rc=fail(err,BAD_STATE);
        else if (!out || !pos || pos>q->meta.ncols) rc=fail(err,UNSUPPORTED);
        else {
            const char *name=q->meta.columns[pos-1];
            unsigned unit=stmt->wide ? 2 : 1;
            uint32_t bytes=(strlen(name)+1)*unit;
            void *buffer=NULL;
            rc=create(stmt->env,D_PARAM,bytes,&buffer,out,false);
            if (rc==OK) {
                Handle *param=*out;
                param->parent=stmt;
                param->name_bytes=bytes-unit;
                param->column=q->meta.result[pos-1];
                copy_message(buffer,bytes,stmt->wide,name);
            } else fail(err,OUT_OF_MEMORY);
        }
    }
    return finish_call("OCIParamGet",stmt,0,rc);
}

// Numeric categories only. Never trace the placeholder, its length or a
// lookup candidate. A decoded name still has to match a parameter exactly.
enum { BN_EXPLICIT=1, BN_TERMINATED=2, BN_INCLUDES_NUL=3, BN_EMPTY=4,
       BN_SIZE=5, BN_ODD=6, BN_ENCODING=7, BN_EMBEDDED_NUL=8 };
typedef struct {
    const unsigned char *data;
    int32_t bytes;
    unsigned form;
} BindName;

// Up to a colon, 30 ASCII characters and one terminator. With -1 there
// is no byte count: read just one ENV unit at a time, including at page
// boundaries. Never retry a failed lookup using a different encoding.
static unsigned decode_bind_name(const BindName *name,bool wide,char text[32]) {
    unsigned unit=wide ? 2 : 1;
    int32_t bytes=name->bytes;
    if (!name->data) return BN_EMPTY;
    if (bytes < -1 || !bytes || bytes>(int32_t)(32*unit)) return BN_SIZE;
    if (bytes>0 && wide && bytes%2) return BN_ODD;
    unsigned units=bytes==-1 ? 32 : (unsigned)bytes/unit;
    unsigned form=bytes==-1 ? BN_TERMINATED : BN_EXPLICIT;
    unsigned n=0;
    for (;n<units;n++) {
        uint16_t c=0;
        uintptr_t address=(uintptr_t)name->data+n*unit;
        if (address<(uintptr_t)name->data ||
            !ReadProcessMemory(GetCurrentProcess(),(const void *)address,&c,unit,NULL))
            return BN_SIZE;
        if (!c) {
            if (bytes!=-1) {
                if (n+1!=units) return BN_EMBEDDED_NUL;
                form=BN_INCLUDES_NUL;
            }
            break;
        }
        if (c>127) return BN_ENCODING;
        text[n]=(char)c;
    }
    unsigned prefix=n && text[0]==':';
    if (n==prefix) return BN_EMPTY;
    if (n-prefix>30) return BN_SIZE;
    text[n]=0;
    return form;
}

static uint32_t bind_position(Handle *stmt,BindName *name) {
    char text[32];
    name->form=decode_bind_name(name,stmt->wide,text);
    if (name->form>BN_INCLUDES_NUL) return 0;
    const char *identifier=text+(text[0]==':');
    AltoraMeta *meta=&stmt->query->meta;
    for (uint32_t i=0;i<meta->nparams;i++)
        if (!_stricmp(identifier,meta->params[i])) return i+1;
    return 0;
}

static AltoraReason set_buffer(Handle *stmt,uint32_t type,void **out,uint32_t pos,
                               BindName *name,Buffer buffer,
                               int32_t bytes,uint16_t dtype,uint32_t mode) {
    if (!stmt) return AR_INVALID_HANDLE;
    Query *q=stmt->query;
    if (stmt->busy || !q) return AR_BAD_STATE;
    bool bind=type==H_BIND;
    if (name) pos=bind_position(stmt,name);
    if (!out) return AR_OUT;
    if (!pos || pos>(bind ? q->meta.nparams : q->meta.ncols)) return AR_POSITION;
    if (!buffer.data) return AR_DATA;
    if (mode) return AR_MODE;
    if (!bind) {
        unsigned tag=q->meta.result[pos-1].tag;
        if (tag==ALTORA_DATE) {
            if (dtype!=SQLT_DAT) return AR_TYPE;
            if (bytes!=7) return AR_SIZE;
        } else {
            if (!define_type(dtype)) return AR_TYPE;
            if (tag==ALTORA_TEXT && dtype!=SQLT_CHR && dtype!=SQLT_STR) return AR_TYPE;
            if (tag==ALTORA_DECIMAL && dtype!=SQLT_NUM && dtype!=SQLT_VNU) return AR_TYPE;
            if (!define_size(dtype,bytes,stmt->wide)) return AR_SIZE;
        }
    } else if (dtype==SQLT_NUM || dtype==SQLT_VNU) {
        if (stmt->env->protocol<10 || q->meta.kind==ALTORA_BLOCK) return AR_TYPE;
        if (dtype==SQLT_NUM && !buffer.length) return AR_DATA;
        if (bytes<(dtype==SQLT_NUM ? 1 : 2) || bytes>UINT16_MAX) return AR_SIZE;
    } else if (dtype==SQLT_DAT) {
        if (!altora_date_input_enabled(stmt->env->protocol,stmt->env->extensions,q->meta.kind)) return AR_TYPE;
        if (bytes!=7) return AR_SIZE;
    } else {
        if (q->meta.direction[pos-1]!=ALTORA_IN && !buffer.indicator) return AR_DATA;
        // SELECT and DML describe names only. Their types come from the OCI bind.
        if (q->meta.param_bytes[pos-1] || (q->meta.kind!=ALTORA_BLOCK && dtype!=SQLT_INT)) {
            if (dtype!=SQLT_CHR && dtype!=SQLT_STR) return AR_TYPE;
            if (dtype==SQLT_CHR && !buffer.length) return AR_DATA;
            if (bytes<=0 || bytes>UINT16_MAX || (stmt->wide && bytes%2)) return AR_SIZE;
        } else {
            if (dtype!=SQLT_INT) return AR_TYPE;
            if (bytes!=4) return AR_SIZE;
        }
    }
    Handle **slot=bind ? &q->binds[pos-1] : &q->defines[pos-1];
    // Some clients reuse the output variable across positions. Accept
    // only a live DEFINE of this preparation, and always publish the
    // destination column's own handle. Binds retain their strict contract.
    if (*out) {
        if (bind) {
            if (!*slot || *out!=external_handle(*slot)) return AR_HANDLE_MISMATCH;
        } else {
            Handle *previous=lookup(*out,H_DEFINE);
            if (!previous || previous->parent!=stmt) return AR_HANDLE_MISMATCH;
        }
    }
    if (!*slot) {
        void *allocated=NULL;
        if (next_buffer==UINTPTR_MAX) return AR_MEMORY;
        if (create(stmt->env,type,0,NULL,&allocated,false)!=OK) return AR_MEMORY;
        *slot=allocated;
        (*slot)->parent=stmt;
        (*slot)->id=next_buffer;
        next_buffer+=2;
    }
    buffer.type=dtype;
    buffer.stride=(uint16_t)bytes;
    (*slot)->buffer=buffer;
    *out=external_handle(*slot);
    return AR_OK;
}

static int register_buffer(const char *fn,uint32_t type,void *statement,void **out,void *error,
                           uint32_t pos,BindName *name,
                           Buffer buffer,int32_t bytes,uint16_t dtype,uint32_t mode,unsigned arrays) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *stmt=validate(statement,H_STMT,err);
    AltoraReason reason=set_buffer(stmt,type,out,pos,name,buffer,bytes,dtype,mode || arrays);
    int rc;
    switch (reason) {
        case AR_OK: rc=OK; break;
        case AR_INVALID_HANDLE: case AR_HANDLE_MISMATCH: rc=INVALID; break;
        case AR_BAD_STATE: rc=fail(err,BAD_STATE); break;
        case AR_MEMORY: rc=fail(err,OUT_OF_MEMORY); break;
        default:
            rc=fail(err,type==H_DEFINE ? BAD_DEFINE :
                        stmt->query->meta.kind==ALTORA_BLOCK ? BLOCK_BIND : BAD_BIND);
            break;
    }
    if (!trace_details(statement,err)) return finish_call(fn,stmt,0,rc);
    if (type==H_BIND) {
        if (!stmt || stmt->busy || !stmt->query || stmt->query->meta.kind!=ALTORA_BLOCK)
            return finish_call(fn,stmt,0,rc);
        // Publish buffer metadata only. No names, pointers, lengths read from
        // the application, indicators or data belong in a diagnostic event.
        Event e=event(stmt);
        unsigned fields=(buffer.indicator ? 1u : 0u) | (buffer.length ? 2u : 0u) |
                        (buffer.rcode ? 4u : 0u) | arrays;
        unlock();
        char form[24]="";
        if (name) snprintf(form,sizeof(form),"form=%u ",name->form);
        trace_call("CALL %s session=%u stmt=%u exec=%u rows=0 pos=%u dtype=%u "
                   "bytes=%d mode=%u %sfields=%u reason=%u rc=%d",fn,e.session,e.stmt,e.execution,
                   pos,(unsigned)dtype,bytes,mode,form,fields,(unsigned)reason,rc);
        return rc;
    }
    Event e=event(stmt);
    unlock();
    trace_call("CALL OCIDefineByPos session=%u stmt=%u exec=%u rows=0 pos=%u dtype=%u "
               "bytes=%d mode=%u reason=%u rc=%d",e.session,e.stmt,e.execution,pos,
               (unsigned)dtype,bytes,mode,(unsigned)reason,rc);
    return rc;
}

int __cdecl OCIBindByName(void *stmt,void **out,void *err,const unsigned char *name,
                         int32_t size,void *data,int32_t bytes,uint16_t dtype,void *ind,
                         uint16_t *len,uint16_t *rcode,uint32_t max,uint32_t *current,uint32_t mode) {
    return register_buffer("OCIBindByName",H_BIND,stmt,out,err,0,&(BindName){name,size,0},
                           (Buffer){.data=data,.indicator=ind,.length=len,.rcode=rcode},
                           bytes,dtype,mode,(max ? 8u : 0u) | (current ? 16u : 0u));
}

int __cdecl OCIBindByPos(void *stmt,void **out,void *err,uint32_t pos,
                        void *data,int32_t bytes,uint16_t dtype,void *ind,
                        uint16_t *len,uint16_t *rcode,uint32_t max,uint32_t *current,uint32_t mode) {
    return register_buffer("OCIBindByPos",H_BIND,stmt,out,err,pos,NULL,
                           (Buffer){.data=data,.indicator=ind,.length=len,.rcode=rcode},
                           bytes,dtype,mode,(max ? 8u : 0u) | (current ? 16u : 0u));
}

int __cdecl OCIDefineByPos(void *stmt,void **out,void *err,uint32_t pos,
                          void *data,int32_t bytes,uint16_t dtype,void *ind,
                          uint16_t *len,uint16_t *rcode,uint32_t mode) {
    return register_buffer("OCIDefineByPos",H_DEFINE,stmt,out,err,pos,NULL,
                           (Buffer){.data=data,.indicator=ind,.length=len,.rcode=rcode},
                           bytes,dtype,mode,0);
}

static bool same_description(const AltoraMeta *a,const AltoraMeta *b) {
    if (a->kind!=b->kind || a->ncols!=b->ncols || a->nparams!=b->nparams) return false;
    for (uint32_t i=0;i<a->ncols;i++) {
        const AltoraColumn *x=&a->result[i],*y=&b->result[i];
        if (x->tag!=y->tag || x->nullability!=y->nullability || x->precision!=y->precision ||
            x->scale!=y->scale || x->wire_bytes!=y->wire_bytes ||
            strcmp(a->columns[i],b->columns[i])) return false;
    }
    for (uint32_t i=0;i<a->nparams;i++)
        if (a->direction[i]!=b->direction[i] || a->param_bytes[i]!=b->param_bytes[i] ||
            strcmp(a->params[i],b->params[i])) return false;
    return true;
}

static int execute_query(Handle *svc,Handle *stmt,Handle *err,uint32_t iters,uint32_t mode,bool unsupported) {
    Query *q=stmt->query;
    if (!q || stmt->busy || !has_session(svc) || (stmt->owner && stmt->owner!=svc))
        return fail(err,BAD_STATE);
    ++stmt->execution;
    q->total=q->fetched=0;
    q->executed=q->eof=false;
    bool is_block=q->meta.kind==ALTORA_BLOCK;
    bool dml=is_dml(q->meta.kind);
    bool select=q->meta.kind==ALTORA_SELECT;
    if (unsupported || iters!=(select ? 0u : 1u) || (mode && (!select || mode!=OCI_DESCRIBE_ONLY)))
        return fail(err,UNSUPPORTED);

    // Bad arguments must not claim an ambiguous statement. Describe never
    // reads a bind, even if the application has already registered it.
    Block *block=NULL;
    uint32_t count=mode==OCI_DESCRIBE_ONLY ? 0 : q->meta.nparams;
    Login *login=svc->login;
    bool stage=is_block || dml || (select && count);
    if (stage) {
        begin_io(stmt,err);
        AltoraReason reason=stage_inputs(q,stmt->wide,&block);
        if (reason) {
            free_block(block);
            int rc=end_io(stmt,err,reason);
            if (reason==AR_INPUT) return fail(err,is_block ? BLOCK_BIND : BAD_BIND);
            if (reason==AR_MEMORY) return fail(err,OUT_OF_MEMORY);
            return rc;
        }
        // Keep busy and pending set until both the RPC and conversion finish.
        AcquireSRWLockExclusive(&registry);
    }
    if (!q->login) {
        stmt->owner=svc;
        attach_query(q,login);
    }
    if (stage) unlock();
    else begin_io(stmt,err);
    AcquireSRWLockExclusive(&login->channel);
    AltoraReason reason=AR_OK;
    if (!q->direct && q->pending_sql) {
        AltoraMeta meta;
        reason=prepare_plan(login,&q->client,&meta,q->pending_sql,q->sql_bytes);
        forget_sql(q);
        if (!reason && !same_description(&q->meta,&meta)) reason=AR_METADATA;
    }
    bool invalid_plan=reason!=AR_OK;
    uint64_t affected=0;
    if (q->direct) {
        reason=direct_sql(login,q->direct,q->pending_sql,q->sql_bytes);
    } else if (!reason && dml) {
        reason=altora_execute_dml(q->client,block->inputs,count,&affected);
    } else if (!reason && is_block) {
        reason=altora_execute_block(q->client,block->slots,count);
        if (!reason) {
            reason=stage_block_outputs(q,stmt->wide,block);
            // E may have consumed a line. Never retry or reuse this session
            // if a peer returned data outside the negotiated ENV profile.
            if (reason) altora_abort(login->connection);
        }
    } else if (!reason) {
        if (mode==OCI_DESCRIBE_ONLY) reason=altora_close_cursor(q->client);
        else if (count) reason=altora_execute_select(q->client,block->inputs,count);
        else reason=altora_execute(q->client,NULL,0);
    }
    ReleaseSRWLockExclusive(&login->channel);
    int rc=end_io(stmt,err,reason);
    if (invalid_plan) reset_query(stmt);
    // A successful E may already have changed data. Never replay it.
    else if (rc==OK && affected>UINT32_MAX) rc=fail(err,OUT_OF_RANGE);
    else if (rc==OK && is_block) publish_block(q,stmt->wide,block);
    else if (rc==OK && mode!=OCI_DESCRIBE_ONLY) {
        q->executed=true;
        q->total=(uint32_t)affected;
        for (uint32_t i=0;i<count;i++) {
            Buffer b=q->binds[i]->buffer;
            if (b.rcode) memset(b.rcode,0,sizeof(*b.rcode));
        }
    }
    free_block(block);
    return rc;
}

int __cdecl OCIStmtExecute(void *service,void *statement,void *error,uint32_t iters,
                          uint32_t offset,const void *snap_in,void *snap_out,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *stmt=validate(statement,H_STMT,err);
    Handle *svc=lookup(service,H_SVC);
    int rc=INVALID;
    if (stmt && svc && stmt->env==svc->env)
        rc=execute_query(svc,stmt,err,iters,mode,offset || snap_in || snap_out);
    if ((rc<0 || mode==OCI_DESCRIBE_ONLY) && trace_details(statement,err)) {
        Event e=event(stmt);
        unsigned code=rc==INVALID ? 0 : err->error_code;
        unsigned reason=rc==INVALID ? AR_INVALID_HANDLE : statement_reason(stmt,err);
        unsigned snap=(snap_in ? 1u : 0u) | (snap_out ? 2u : 0u);
        unlock();
        trace_call("CALL OCIStmtExecute session=%u stmt=%u exec=%u rows=0 "
                   "iters=%u offset=%u mode=%u snap=%u code=%u reason=%u rc=%d",
                   e.session,e.stmt,e.execution,iters,offset,mode,snap,code,reason,rc);
        return rc;
    }
    return finish_call("OCIStmtExecute",stmt,rc==OK ? stmt->query->total : 0,rc);
}

static int transaction(const char *name,void *service,void *error,uint32_t flags,SqlDirect command) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *svc=validate(service,H_SVC,err);
    int rc=INVALID;
    uint32_t id=svc ? svc->id : 0;
    if (svc) {
        Login *login=svc->login;
        if (!has_session(svc) || !login) rc=fail(err,BAD_STATE);
        else if (flags) rc=fail(err,UNSUPPORTED);
        else {
            const char *sql=command==SD_COMMIT ? "commit" : "rollback";
            begin_io(NULL,err);
            AcquireSRWLockExclusive(&login->channel);
            AltoraReason reason=direct_sql(login,command,(const unsigned char *)sql,strlen(sql));
            ReleaseSRWLockExclusive(&login->channel);
            rc=end_io(NULL,err,reason);
        }
    }
    unlock();
    trace_call("CALL %s session=%u flags=%u rc=%d",name,id,flags,rc);
    return rc;
}

int __cdecl OCITransCommit(void *service,void *error,uint32_t flags) {
    return transaction("OCITransCommit",service,error,flags,SD_COMMIT);
}

int __cdecl OCITransRollback(void *service,void *error,uint32_t flags) {
    return transaction("OCITransRollback",service,error,flags,SD_ROLLBACK);
}

static int deliver(Query *q,Handle *err,const AltoraCell *rows,uint32_t count,uint32_t limit) {
    uint32_t cols=q->meta.ncols;
    if (count>UINT32_MAX-q->total) return fail(err,OUT_OF_RANGE);
    // Each text cell is validated by the client and bounded by the frame.
    // Reserve up to two bytes per UTF-8 byte for UTF-16 output.
    size_t capacity=0;
    for (uint32_t i=0;i<count*cols;i++) capacity+=rows[i].exact ? 22 : 2*rows[i].bytes;
    size_t size=sizeof(Converted)*count*cols+capacity;
    Converted *out=count ? HeapAlloc(GetProcessHeap(),HEAP_ZERO_MEMORY,size) : NULL;
    if (count && !out) return fail(err,OUT_OF_MEMORY);
    unsigned char *scratch=count ? (unsigned char *)(out+count*cols) : NULL;
    int rc=ERROR_STATUS;
    for (uint32_t c=0;c<cols;c++) {
        Handle *def=q->defines[c];
        for (uint32_t r=0;r<count;r++) {
            uint32_t i=r*cols+c;
            if (q->meta.column_bytes[c]) {
                if (!convert_cell(&rows[i],def->wide,def->buffer,&out[i],scratch)) goto done;
                scratch+=out[i].bytes;
            } else if (rows[i].is_null) {
                if (!def->buffer.indicator) goto done;
            } else if (rows[i].exact) {
                const AltoraColumn *d=&q->meta.result[c];
                Buffer b=def->buffer;
                out[i].text=scratch;
                out[i].bytes=d->tag==ALTORA_DATE
                    ? exact_date(scratch,b.stride,rows[i].exact)
                    : exact_number(scratch,b.stride,rows[i].exact,d->precision,d->scale,b.type==SQLT_VNU);
                if (!out[i].bytes) goto done;
                scratch+=22;
            } else if (!fits_output(def->buffer,def->wide,rows[i].number)) goto done;
        }
    }
    for (uint32_t c=0;c<cols;c++) {
        Handle *def=q->defines[c];
        Buffer b=def->buffer;
        for (uint32_t r=0;r<count;r++) {
            uint32_t i=r*cols+c;
            uint16_t bytes=0;
            if (q->meta.result[c].tag==ALTORA_INTEGER) {
                if (!rows[i].is_null) bytes=write_output(b,def->wide,r,rows[i].number);
            } else {
                unsigned char *dest=(unsigned char *)b.data+r*b.stride;
                if (!rows[i].is_null) {
                    bytes=out[i].bytes;
                    memcpy(dest,out[i].text,bytes);
                }
                if (q->meta.column_bytes[c]) finish_text(b,def->wide,dest,bytes,rows[i].is_null);
            }
            if (b.indicator) b.indicator[r]=rows[i].is_null ? -1 : 0;
            if (b.length) b.length[r]=bytes;
            if (b.rcode) b.rcode[r]=0;
        }
    }
    q->fetched=count;
    q->total+=count;
    q->eof=count<limit;
    rc=q->eof ? OCI_NO_DATA : OK;
done:
    if (out) {
        SecureZeroMemory(out,size);
        HeapFree(GetProcessHeap(),0,out);
    }
    if (rc==ERROR_STATUS) {
        // The wire cursor already advanced. Require another Execute.
        q->executed=false;
        return fail(err,OUT_OF_RANGE);
    }
    return rc;
}

static int fetch_query(Handle *stmt,Handle *err,uint32_t limit,uint16_t orientation,
                       int32_t offset,uint32_t mode) {
    Query *q=stmt->query;
    if (!q || stmt->busy) return fail(err,BAD_STATE);
    q->fetched=0;
    if (q->meta.kind!=ALTORA_SELECT || !q->executed) return fail(err,BAD_STATE);
    if (orientation!=FETCH_NEXT || offset || mode || !limit || limit>1024)
        return fail(err,UNSUPPORTED);
    if (q->eof) return OCI_NO_DATA;
    for (uint32_t c=0;c<q->meta.ncols;c++)
        if (!q->defines[c]) return fail(err,BAD_DEFINE);

    size_t bytes=limit*q->meta.ncols*sizeof(AltoraCell);
    AltoraCell *rows=HeapAlloc(GetProcessHeap(),0,bytes);
    if (!rows) return fail(err,OUT_OF_MEMORY);
    uint32_t count=0;
    begin_io(stmt,err);
    AcquireSRWLockExclusive(&q->login->channel);
    AltoraReason reason=altora_fetch_cells(q->client,limit,rows,&count);
    ReleaseSRWLockExclusive(&q->login->channel);
    int rc=end_io(stmt,err,reason);
    if (rc==OK) rc=deliver(q,err,rows,count,limit);
    if (rc==ERROR_STATUS) q->executed=false;
    SecureZeroMemory(rows,bytes);
    HeapFree(GetProcessHeap(),0,rows);
    return rc;
}

static int fetch(const char *name,void *statement,void *error,uint32_t limit,
                 uint16_t orientation,int32_t offset,uint32_t mode) {
    AcquireSRWLockExclusive(&registry);
    Handle *err=lookup(error,H_ERROR);
    Handle *stmt=validate(statement,H_STMT,err);
    int rc=stmt ? fetch_query(stmt,err,limit,orientation,offset,mode) : INVALID;
    return finish_call(name,stmt,rc>=0 ? stmt->query->fetched : 0,rc);
}

int __cdecl OCIStmtFetch2(void *statement,void *error,uint32_t limit,uint16_t orientation,
                         int32_t offset,uint32_t mode) {
    return fetch("OCIStmtFetch2",statement,error,limit,orientation,offset,mode);
}

int __cdecl OCIStmtFetch(void *statement,void *error,uint32_t limit,uint16_t orientation,uint32_t mode) {
    return fetch("OCIStmtFetch",statement,error,limit,orientation,0,mode);
}
