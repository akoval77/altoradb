// Private loopback pilot. One TCP stream per connection. Never log wire data.
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "altora_client.h"
#include "sql-exact.h"

// Only client-timing.c enables measurements in its temporary test DLL.
#ifndef TRACE_E
#define TRACE_E(event) ((void)0)
#endif

#ifndef __i386__
#error The pilot encodes little-endian Win32 integers.
#endif

enum { V2=2, V3=3, V6=6, V7=7, V8=8, V9=9, V10=10, V11=11,
       MAX_FRAME=1<<20, MAX_TEXT=4000, MAX_BLOCK_TEXT=32767,
       IO_TIMEOUT=5000, EXECUTE_TIMEOUT=30000,
       CELL_NULL=0, CELL_NUMBER=1, CELL_TEXT=2, CELL_DECIMAL_INPUT=5,
       RESULT_CURSOR=1, RESULT_COUNT=2, RESULT_BLOCK=3 };

struct AltoraConnection {
    SOCKET socket;
    unsigned char version;
    uint32_t extensions;
    uint64_t last_request;
    SRWLOCK control;
    CONDITION_VARIABLE sent;
    int sending;
    AltoraBreak active; // H credentials and the current E only, never a queued request
    AltoraClient *statements;
};

struct AltoraClient {
    AltoraConnection *connection;
    AltoraClient *next;
    uint64_t plan, cursor;
    AltoraMeta meta;
    uint32_t row_size;
    unsigned char *batch;
    uint32_t used;
};

uint16_t altora_port(void) {
    WCHAR text[6];
    DWORD n=GetEnvironmentVariableW(L"ALTORA_OCI_TEST_PORT",text,6);
    if (!n || n>=6) return 0;
    unsigned port=0;
    for (DWORD i=0;i<n;i++) {
        if (text[i]<L'0' || text[i]>L'9') return 0;
        port=port*10+(text[i]-L'0');
    }
    return port<=65535 ? (uint16_t)port : 0;
}

static void release_batch(AltoraClient *c) {
    if (!c->batch) return;
    SecureZeroMemory(c->batch,c->used);
    free(c->batch);
    c->batch=NULL;
    c->used=0;
}

// The peer supplies bytes, never a message or a trace identifier.
#define REASON(name) [AR_##name]=#name
static const char *const reasons[]={
    REASON(MEMORY), REASON(INPUT), REASON(WSA), REASON(CONNECT), REASON(CLOSED),
    REASON(TRANSPORT), REASON(PROTOCOL), REASON(VERSION), REASON(METADATA), REASON(REJECTED),
    REASON(SYNTAX), REASON(EXPECTED_DUAL), REASON(UNKNOWN_NAME), REASON(SQL_LENGTH),
    REASON(NAME_LENGTH), REASON(ORDER_POSITION), REASON(BRANCH_LIMIT), REASON(COLUMN_LIMIT),
    REASON(COLUMN_COUNT), REASON(PARAM_LIMIT), REASON(NESTING_LIMIT), REASON(NUMERIC_OVERFLOW),
    REASON(DIVISION_BY_ZERO), REASON(FRACTIONAL_RESULT), REASON(INVALID_PLAN), REASON(BIND_COUNT),
    REASON(FETCH_LIMIT), REASON(FRAME_SIZE), REASON(BAD_REQUEST), REASON(ALREADY_OPEN),
    REASON(BAD_VERSION), REASON(HANDSHAKE_REQUIRED), REASON(BAD_ENCODING), REASON(NO_STATEMENT),
    REASON(NO_CURSOR), REASON(UNKNOWN_OPCODE), REASON(TYPE_MISMATCH), REASON(STRING_LENGTH),
    REASON(STATEMENT_LIMIT), REASON(RESULT_LIMIT), REASON(BAD_REQUEST_ID),
    REASON(CANCELLED), REASON(NO_ENTROPY), REASON(ID_EXHAUSTED), REASON(BIND_DIRECTION),
    REASON(OUT_CAPACITY), [AR_ORU_10027]="ORU-10027", [AR_ORU_10028]="ORU-10028",
    REASON(ACTION_LIMIT), REASON(OUTPUT_LIMIT), REASON(NO_TABLE),
    REASON(ARRAY_INDEX), REASON(INVALID_NUMLINES),
    REASON(DUPLICATE_KEY), REASON(STALE_TABLE), REASON(TABLE_EXISTS), REASON(NOT_NULL),
    REASON(NO_SAVEPOINT), REASON(SAVEPOINT_LIMIT), REASON(WRITE_BUSY), REASON(DEADLOCK),
    REASON(NO_REQUEST), REASON(DUPLICATE_COLUMN), REASON(MULTIPLE_PRIMARY_KEYS),
    REASON(BUILTIN_TABLE), REASON(NO_SCHEMA), REASON(ACCESS_DENIED),
    REASON(DECIMAL_PRECISION), REASON(DECIMAL_SCALE), REASON(INVALID_DATE)
};
#undef REASON

const char *altora_reason(AltoraReason reason) {
    return (unsigned)reason<ARRAYSIZE(reasons) && reasons[reason] ? reasons[reason] : "REJECTED";
}

static AltoraReason rejection(const char *code,uint32_t n) {
    for (unsigned i=AR_SYNTAX;i<ARRAYSIZE(reasons);i++) {
        const char *name=reasons[i];
        if (name && strlen(name)==n && !memcmp(code,name,n)) return (AltoraReason)i;
    }
    return AR_REJECTED;
}

void altora_forget_control(AltoraConnection *c) {
    AcquireSRWLockExclusive(&c->control);
    SecureZeroMemory(&c->active,sizeof(c->active));
    c->sending=0;
    WakeAllConditionVariable(&c->sent);
    ReleaseSRWLockExclusive(&c->control);
}

static void publish_execute(AltoraConnection *c,uint64_t request,int sending) {
    AcquireSRWLockExclusive(&c->control);
    c->active.request=request;
    c->sending=sending;
    if (!sending) WakeAllConditionVariable(&c->sent);
    ReleaseSRWLockExclusive(&c->control);
}

// OCIBreak has dropped registry and pinned this connection. Wait only for
// the final send of the snapshotted E, never for a response or another E.
static int execute_sent(AltoraConnection *c,uint64_t request) {
    ULONGLONG deadline=GetTickCount64()+IO_TIMEOUT;
    AcquireSRWLockExclusive(&c->control);
    while (c->active.request==request && c->sending) {
        ULONGLONG now=GetTickCount64();
        if (now>=deadline || !SleepConditionVariableSRW(&c->sent,&c->control,
                                                        (DWORD)(deadline-now),0)) break;
    }
    int sent=c->active.request==request && !c->sending;
    ReleaseSRWLockExclusive(&c->control);
    return sent;
}

AltoraReason altora_break_snapshot(AltoraConnection *c,AltoraBreak *copy) {
    if (!copy) return AR_INPUT;
    SecureZeroMemory(copy,sizeof(*copy));
    if (!c) return AR_NO_REQUEST;
    AcquireSRWLockShared(&c->control);
    if (c->active.request) memcpy(copy,&c->active,sizeof(*copy));
    ReleaseSRWLockShared(&c->control);
    return copy->request ? AR_OK : AR_NO_REQUEST;
}

static AltoraReason poison(AltoraConnection *c,AltoraReason reason) {
    altora_forget_control(c);
    if (c->socket!=INVALID_SOCKET) closesocket(c->socket);
    c->socket=INVALID_SOCKET;
    return reason;
}

static int send_bytes(SOCKET s,const void *data,uint32_t n) {
    const char *p=data;
    while (n) {
        int k=send(s,p,(int)n,0);
        if (k<=0) return 0;
        p+=k; n-=(uint32_t)k;
    }
    return 1;
}

// Use an absolute deadline across every part of a reply. No other reader
// can consume a ready byte on this stream. Keep SO_RCVTIMEO unchanged.
static int ready(SOCKET s,int connecting,ULONGLONG deadline) {
    ULONGLONG now=GetTickCount64();
    if (now>=deadline) {
        TRACE_E(measure_failure("expired"));
        return 0;
    }
    DWORD left=(DWORD)(deadline-now);
    struct timeval limit={left/1000,(left%1000)*1000};
    fd_set io,errors;
    FD_ZERO(&io);
    FD_SET(s,&io);
    errors=io;
    int n=select(0,connecting ? NULL : &io,connecting ? &io : NULL,&errors,&limit);
    int ok=n>0 && !FD_ISSET(s,&errors) && FD_ISSET(s,&io);
    TRACE_E(if (!ok) measure_failure(n==0 ? "timeout" : n<0 ? "select_error" : "exception"));
    return ok;
}

static int receive_bytes(SOCKET s,void *data,uint32_t n,ULONGLONG deadline) {
    char *p=data;
    while (n) {
        if (deadline && !ready(s,0,deadline)) return 0;
        int k=recv(s,p,(int)n,0);
        TRACE_E(if (k<=0) measure_failure(k ? "recv_error" : "eof"));
        if (k<=0) return 0;
        p+=k; n-=(uint32_t)k;
    }
    return 1;
}

// Receive only into a buffer sized by the caller, never by the peer.
static AltoraReason reply(AltoraConnection *c,unsigned char op,uint64_t expected,
                          void *response,uint32_t capacity,uint32_t *used,ULONGLONG deadline) {
    SOCKET s=c->socket;
    uint32_t n;
    TRACE_E(sample.stage="length");
    if (!receive_bytes(s,&n,4,deadline)) return poison(c,AR_TRANSPORT);
    if (!n || n>MAX_FRAME) return poison(c,AR_PROTOCOL);
    unsigned char status;
    TRACE_E(sample.stage="status");
    if (!receive_bytes(s,&status,1,deadline)) return poison(c,AR_TRANSPORT);
    n--;
    if (expected) {
        uint64_t id;
        if (n<8) return poison(c,AR_PROTOCOL);
        TRACE_E(sample.stage="echo");
        if (!receive_bytes(s,&id,8,deadline)) return poison(c,AR_TRANSPORT);
        if (id!=expected) return poison(c,AR_PROTOCOL);
        n-=8;
    }
    if (status==1) {
        char code[40];
        if (!n || n>sizeof(code)) return poison(c,AR_PROTOCOL);
        TRACE_E(sample.stage="error");
        if (!receive_bytes(s,code,n,deadline)) return poison(c,AR_TRANSPORT);
        if (expected || op=='H') {
            for (uint32_t i=0;i<n;i++) {
                if (c->version>=V6 && (code[i]=='-' || (code[i]>='0' && code[i]<='9'))) continue;
                if (code[i]!='_' && (code[i]<'A' || code[i]>'Z')) return poison(c,AR_PROTOCOL);
            }
        }
        AltoraReason err=rejection(code,n);
        return err==AR_BAD_REQUEST_ID ? poison(c,err) : err;
    }
    if (status || n>capacity) return poison(c,AR_PROTOCOL);
    TRACE_E(sample.stage="payload");
    if (!receive_bytes(s,response,n,deadline)) return poison(c,AR_TRANSPORT);
    *used=n;
    return AR_OK;
}

// After the handshake for v3 and later, prefix every request with its ID and, where
// applicable, the nonzero statement/cursor ID. Never retry a partial RPC.
static AltoraReason rpc(AltoraConnection *c,unsigned char op,uint64_t target,
                        const void *request,uint32_t size,void *response,uint32_t capacity,uint32_t *used) {
    SOCKET s=c->socket;
    if (s==INVALID_SOCKET) return AR_CLOSED;
    uint64_t ids[2]={0,target};
    uint32_t prefix=0;
    if (c->version>=V3) {
        if (c->last_request==UINT64_MAX) return poison(c,AR_ID_EXHAUSTED);
        ids[0]=++c->last_request;
        prefix=target ? 16 : 8;
    }
    if (size>MAX_FRAME-1-prefix) return AR_FRAME_SIZE;
    uint32_t n=1+prefix+size;
    int sent=send_bytes(s,&n,4) && send_bytes(s,&op,1) && send_bytes(s,ids,prefix);
    SecureZeroMemory(ids,sizeof(ids));
    if (!sent) return poison(c,AR_TRANSPORT);
    // A peer can read the last byte before send returns. Reserve the address
    // before sending the E payload (at least the bind count). Only a successful
    // send enables K. No control or registry lock spans network I/O.
    int execute=op=='E' && c->version>=V6;
    if (execute) publish_execute(c,c->last_request,1);
    if (!send_bytes(s,request,size)) return poison(c,AR_TRANSPORT);
    ULONGLONG deadline=0;
    if (execute) {
        publish_execute(c,c->last_request,0);
        deadline=GetTickCount64()+EXECUTE_TIMEOUT;
        TRACE_E(measure_begin(deadline-EXECUTE_TIMEOUT));
    } else if (op=='K') deadline=GetTickCount64()+IO_TIMEOUT;
    AltoraReason result=reply(c,op,c->last_request,response,capacity,used,deadline);
    TRACE_E(if (execute) sample.active=0);
    if (execute) publish_execute(c,0,0);
    return result;
}

static AltoraReason close_id(AltoraConnection *connection,unsigned char op,uint64_t id) {
    uint32_t n;
    return rpc(connection,op,id,NULL,0,NULL,0,&n);
}

void altora_abort(AltoraConnection *connection) {
    if (connection) poison(connection,AR_CLOSED);
}

AltoraReason altora_disconnect(AltoraConnection *connection) {
    if (!connection) return AR_INPUT;
    AltoraReason err=AR_OK;
    if (connection->version>=V3) err=close_id(connection,'C',0);
    poison(connection,err);
    // Statements and their published text buffers belong to the caller.
    while (connection->statements) {
        AltoraClient *c=connection->statements;
        connection->statements=c->next;
        c->connection=NULL;
        c->next=NULL;
    }
    free(connection);
    WSACleanup();
    return err;
}

AltoraReason altora_close(AltoraClient *c) {
    if (!c) return AR_OK;
    AltoraReason err=AR_OK;
    AltoraConnection *connection=c->connection;
    if (connection) {
        if (connection->version==V2) err=altora_disconnect(connection);
        else {
            err=close_id(connection,'R',c->plan);
            AltoraClient **link=&connection->statements;
            while (*link!=c) link=&(*link)->next;
            *link=c->next;
        }
    }
    release_batch(c);
    free(c);
    return err;
}

AltoraReason altora_close_cursor(AltoraClient *c) {
    if (!c) return AR_INPUT;
    if (!c->connection || c->connection->socket==INVALID_SOCKET) return AR_CLOSED;
    if (c->connection->version<V3 || c->meta.kind!=ALTORA_SELECT) return AR_UNSUPPORTED;
    if (!c->cursor) return AR_OK;
    AltoraReason err=close_id(c->connection,'X',c->cursor);
    if (!err) c->cursor=0;
    return err;
}

static int names(const unsigned char **p,const unsigned char *end,uint32_t *count,char out[][31],
                 int allow_dollar) {
    if (end-*p<4) return 0;
    memcpy(count,*p,4); *p+=4;
    if (*count>32) return 0;
    for (uint32_t i=0;i<*count;i++) {
        if (*p>=end) return 0;
        unsigned n=*(*p)++;
        if (!n || n>30 || end-*p<(int)n) return 0;
        for (unsigned j=0;j<n;j++) {
            unsigned char ch=(*p)[j];
            if (j && allow_dollar && ch=='$') continue;
            if (!(ch>='A' && ch<='Z') && !(j && (ch=='_' || (ch>='0' && ch<='9')))) return 0;
        }
        memcpy(out[i],*p,n); out[i][n]=0; *p+=n;
    }
    return 1;
}

static SOCKET loopback(uint16_t port) {
    SOCKET s=socket(AF_INET,SOCK_STREAM,IPPROTO_TCP);
    struct sockaddr_in a={0};
    a.sin_family=AF_INET;
    a.sin_port=htons(port);
    a.sin_addr.s_addr=htonl(INADDR_LOOPBACK);
    DWORD timeout=IO_TIMEOUT;
    int one=1;
    u_long async=1;
    if (s==INVALID_SOCKET ||
        setsockopt(s,SOL_SOCKET,SO_RCVTIMEO,(const char *)&timeout,sizeof(timeout)) ||
        setsockopt(s,SOL_SOCKET,SO_SNDTIMEO,(const char *)&timeout,sizeof(timeout)) ||
        setsockopt(s,IPPROTO_TCP,TCP_NODELAY,(const char *)&one,sizeof(one)) ||
        ioctlsocket(s,FIONBIO,&async)) goto fail;
    if (connect(s,(struct sockaddr *)&a,sizeof(a))) {
        if (WSAGetLastError()!=WSAEWOULDBLOCK || !ready(s,1,GetTickCount64()+IO_TIMEOUT)) goto fail;
        int error=0,len=sizeof(error);
        if (getsockopt(s,SOL_SOCKET,SO_ERROR,(char *)&error,&len) || error) goto fail;
    }
    async=0;
    if (ioctlsocket(s,FIONBIO,&async)) goto fail;
    return s;
fail:
    if (s!=INVALID_SOCKET) closesocket(s);
    return INVALID_SOCKET;
}

AltoraReason altora_break_send(AltoraConnection *source,AltoraBreak *copy) {
    if (!copy) return AR_INPUT;
    AltoraReason result=AR_NO_REQUEST;
    if (source && copy->request && copy->session && copy->port &&
        execute_sent(source,copy->request)) {
        // No H on the control socket. Reuse RPC framing and echo validation
        // with the exact E number, even if the main stream has moved on.
        AltoraConnection control={0};
        control.version=source->version;
        control.last_request=copy->request-1;
        control.socket=loopback(copy->port);
        result=AR_CONNECT;
        if (control.socket!=INVALID_SOCKET) {
            uint32_t n;
            result=rpc(&control,'K',copy->session,copy->secret,sizeof(copy->secret),NULL,0,&n);
            if (control.socket!=INVALID_SOCKET) closesocket(control.socket);
        }
        SecureZeroMemory(&control,sizeof(control));
    }
    SecureZeroMemory(copy,sizeof(*copy));
    return result;
}

static int valid_features(unsigned char version,uint32_t features,uint32_t extensions) {
    switch (version) {
    case V3: return (features&3)==3;
    case V6: return features==31;
    case V7: return features==63;
    case V8: return features==127;
    case V9: return features==255;
    case V10: return features==511;
    case V11: return features==(511 | extensions);
    default: return 0;
    }
}

static AltoraReason open_connection(AltoraConnection **out,uint16_t port,unsigned char version,
                                     uint32_t extensions) {
    if (!out) return AR_INPUT;
    *out=NULL;
    if (!port || (extensions & ~(ALTORA_DATE_FILTER | ALTORA_NUMBER_FILTER))) return AR_INPUT;
    WSADATA w;
    if (WSAStartup(MAKEWORD(2,2),&w)) return AR_WSA;
    AltoraConnection *c=calloc(1,sizeof(*c));
    if (!c) {WSACleanup();return AR_MEMORY;}
    InitializeSRWLock(&c->control);
    InitializeConditionVariable(&c->sent);
    AltoraReason err=AR_CONNECT;
    c->socket=loopback(port);
    if (c->socket==INVALID_SOCKET) goto fail;
    unsigned char hello[31]={0};
    uint32_t n;
    uint32_t expected=version>=V3 ? sizeof(hello) : 1;
    unsigned char request[5]={version};
    if (version==V11) memcpy(request+1,&extensions,sizeof(extensions));
    err=rpc(c,'H',0,request,version==V11 ? sizeof(request) : 1,hello,expected,&n);
    if (!err && (n!=expected || hello[0]!=version)) err=AR_VERSION;
    if (!err && version>=V3) {
        uint32_t features;
        memcpy(&features,hello+1,4);
        memcpy(&c->active.session,hello+5,8);
        memcpy(&c->active.port,hello+13,2);
        if (!valid_features(version,features,extensions) || !c->active.session || !c->active.port) err=AR_VERSION;
        else if (version>=V6) memcpy(c->active.secret,hello+15,sizeof(c->active.secret));
        else altora_forget_control(c);
    }
    SecureZeroMemory(hello,sizeof(hello));
    if (err) goto fail;
    c->version=version;
    c->extensions=extensions;
    *out=c;
    return AR_OK;
fail:
    altora_disconnect(c);
    return err;
}

AltoraReason altora_connect(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V3,0);
}

AltoraReason altora_connect_v6(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V6,0);
}

AltoraReason altora_connect_v7(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V7,0);
}

AltoraReason altora_connect_v8(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V8,0);
}

AltoraReason altora_connect_v9(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V9,0);
}

AltoraReason altora_connect_v10(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V10,0);
}

AltoraReason altora_connect_v11_extensions(AltoraConnection **out,uint16_t port,uint32_t extensions) {
    return open_connection(out,port,V11,extensions);
}

AltoraReason altora_connect_v11(AltoraConnection **out,uint16_t port) {
    return altora_connect_v11_extensions(out,port,ALTORA_DATE_FILTER);
}

static int valid_id(const AltoraConnection *connection,uint64_t id,int cursor) {
    if (!id) return 0;
    for (AltoraClient *p=connection->statements;p;p=p->next) {
        if (id==p->plan && (!cursor || connection->version>=V6)) return 0;
        if (id==p->cursor && (cursor || connection->version>=V6)) return 0;
    }
    return 1;
}

// The descriptor and the permitted non-NULL cell width are a single contract.
static int read_descriptor(const unsigned char *p,AltoraColumn *d) {
    d->tag=p[0];
    d->nullability=p[1];
    d->precision=p[2];
    d->scale=p[3];
    memcpy(&d->wire_bytes,p+4,4);
    if (d->nullability>2) return 0;
    switch (d->tag) {
    case ALTORA_INTEGER: return d->precision==19 && !d->scale && d->wire_bytes==8;
    case ALTORA_TEXT: return !d->precision && !d->scale && d->wire_bytes && d->wire_bytes<=MAX_TEXT;
    case ALTORA_DECIMAL:
        return d->precision && d->precision<=38 && d->scale<=d->precision && d->wire_bytes==16;
    case ALTORA_DATE: return !d->precision && !d->scale && d->wire_bytes==7;
    default: return 0;
    }
}

static int description(AltoraClient *c,const unsigned char *p,const unsigned char *end,unsigned version) {
    int typed=version>=V6;
    int descriptors=version>=V7;
    AltoraMeta *m=&c->meta;
    m->kind=ALTORA_SELECT;
    if (typed) {
        if (p==end) return 0;
        m->kind=*p++;
        if (m->kind<ALTORA_SELECT || m->kind>ALTORA_BLOCK) return 0;
    }
    if (!names(&p,end,&m->ncols,m->columns,typed) || !names(&p,end,&m->nparams,m->params,0) ||
        (m->kind==ALTORA_SELECT)!=(m->ncols!=0)) return 0;
    if (end-p!=(int)(m->kind==ALTORA_BLOCK ? 5*m->nparams : (descriptors ? 8 : 4)*m->ncols)) return 0;
    for (uint32_t i=0;i<m->nparams;i++) {
        for (uint32_t j=0;j<i;j++) if (!strcmp(m->params[i],m->params[j])) return 0;
        m->direction[i]=ALTORA_IN;
        if (m->kind==ALTORA_BLOCK) {
            m->direction[i]=*p++;
            memcpy(&m->param_bytes[i],p,4); p+=4;
            if (m->direction[i]<ALTORA_IN || m->direction[i]>ALTORA_IN_OUT ||
                (m->param_bytes[i] && m->param_bytes[i]!=MAX_BLOCK_TEXT)) return 0;
        }
    }
    for (uint32_t i=0;i<m->ncols;i++) {
        AltoraColumn *d=&m->result[i];
        if (descriptors) {
            if (!read_descriptor(p,d)) return 0;
            p+=8;
        } else {
            uint32_t width;
            memcpy(&width,p,4); p+=4;
            if (width>MAX_TEXT) return 0;
            *d=width ? (AltoraColumn){ALTORA_TEXT,0,0,0,width}
                     : (AltoraColumn){ALTORA_INTEGER,0,19,0,8};
        }
        if (d->tag==ALTORA_TEXT) m->column_bytes[i]=d->wire_bytes;
        c->row_size+=d->wire_bytes+(d->tag==ALTORA_TEXT ? 5 : 1);
    }
    return 1;
}

AltoraReason altora_prepare_on(AltoraClient **out,AltoraConnection *connection,
                               const unsigned char *sql,uint32_t bytes,AltoraMeta *meta) {
    if (!out) return AR_INPUT;
    *out=NULL;
    if (!connection || !sql || !bytes || bytes>65536 || !meta) return AR_INPUT;
    if (connection->socket==INVALID_SOCKET) return AR_CLOSED;
    AltoraClient *c=calloc(1,sizeof(*c));
    if (!c) return AR_MEMORY;
    unsigned char buf[8+1+2*(4+32*31)+32*8];
    uint32_t n;
    AltoraReason err=rpc(connection,'P',0,sql,bytes,buf,sizeof(buf),&n);
    if (err) {free(c);return err;}
    const unsigned char *p=buf;
    if (connection->version>=V3) {
        if (n>=8) memcpy(&c->plan,p,8);
        if (!valid_id(connection,c->plan,0)) {free(c);return poison(connection,AR_PROTOCOL);}
        p+=8;
    }
    if (!description(c,p,buf+n,connection->version)) {
        free(c);
        return poison(connection,AR_METADATA);
    }
    c->connection=connection;
    c->next=connection->statements;
    connection->statements=c;
    *meta=c->meta;
    *out=c;
    return AR_OK;
}

AltoraReason altora_prepare_typed(AltoraClient **out,uint16_t port,const unsigned char *sql,
                                  uint32_t bytes,AltoraMeta *meta) {
    if (!out) return AR_INPUT;
    *out=NULL;
    if (!sql || !bytes || bytes>65536 || !meta) return AR_INPUT;
    AltoraConnection *connection;
    AltoraReason err=open_connection(&connection,port,V2,0);
    if (err) return err;
    err=altora_prepare_on(out,connection,sql,bytes,meta);
    if (err) altora_disconnect(connection);
    return err;
}

AltoraReason altora_prepare(AltoraClient **out,uint16_t port,const unsigned char *sql,
                           uint32_t bytes,AltoraMeta *meta) {
    AltoraReason err=altora_prepare_typed(out,port,sql,bytes,meta);
    if (err) return err;
    for (uint32_t i=0;i<meta->ncols;i++) {
        if (meta->column_bytes[i]) {
            altora_close(*out);
            *out=NULL;
            return AR_TYPE_MISMATCH;
        }
    }
    return AR_OK;
}

// A rejected re-execution must not expose rows from the previous cursor.
static AltoraReason reject_select(AltoraClient *c,AltoraReason reason) {
    AltoraReason err=altora_close_cursor(c);
    return err ? poison(c->connection,err) : reason;
}

static AltoraReason execute_cursor(AltoraClient *c,const unsigned char *buf,uint32_t size) {
    AltoraConnection *connection=c->connection;
    int typed=connection->version>=V6;
    unsigned char reply[9];
    uint32_t n,expected=typed ? 9 : connection->version==V3 ? 8 : 0;
    uint64_t cursor;
    AltoraReason err=rpc(connection,'E',c->plan,buf,size,reply,expected,&n);
    if (err || !expected) {
        c->cursor=0;
        return err;
    }
    if (n!=expected || (typed && reply[0]!=RESULT_CURSOR)) return poison(connection,AR_PROTOCOL);
    memcpy(&cursor,reply+typed,8);
    if (!valid_id(connection,cursor,1)) return poison(connection,AR_PROTOCOL);
    c->cursor=cursor;
    return AR_OK;
}

AltoraReason altora_execute(AltoraClient *c,const int64_t *values,uint32_t count) {
    if (!c || count>32 || (count && !values)) return AR_INPUT;
    AltoraConnection *connection=c->connection;
    if (!connection || connection->socket==INVALID_SOCKET) return AR_CLOSED;
    if (c->meta.kind!=ALTORA_SELECT) return AR_UNSUPPORTED;
    int typed=connection->version>=V6;
    if (typed && count!=c->meta.nparams) return reject_select(c,AR_BIND_COUNT);
    unsigned char buf[4+32*9];
    memcpy(buf,&count,4);
    unsigned char *p=buf+4;
    for (uint32_t i=0;i<count;i++) {
        if (typed) *p++=CELL_NUMBER;
        memcpy(p,&values[i],8); p+=8;
    }
    AltoraReason err=execute_cursor(c,buf,(uint32_t)(p-buf));
    SecureZeroMemory(buf,sizeof(buf));
    return err;
}

static int valid_text(const unsigned char *p,uint32_t n) {
    return !n || (!memchr(p,0,n) &&
        MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,(const char *)p,(int)n,NULL,0)>0);
}

static AltoraReason direct_sql(AltoraConnection *c,unsigned char op,const unsigned char *sql,uint32_t bytes) {
    if (!c || !sql || !bytes || bytes>65536) return AR_INPUT;
    if (c->socket==INVALID_SOCKET) return AR_CLOSED;
    if (c->version<V6) return AR_UNSUPPORTED;
    if (!valid_text(sql,bytes)) return AR_BAD_ENCODING;
    uint32_t n;
    return rpc(c,op,0,sql,bytes,NULL,0,&n);
}

AltoraReason altora_ddl(AltoraConnection *c,const unsigned char *sql,uint32_t bytes) {
    return direct_sql(c,'D',sql,bytes);
}

AltoraReason altora_transaction(AltoraConnection *c,const unsigned char *sql,uint32_t bytes) {
    return direct_sql(c,'T',sql,bytes);
}

static unsigned char *write_cell(unsigned char *p,const AltoraCell *v) {
    if (v->is_null || (v->text && !v->bytes)) {
        *p++=CELL_NULL;
    } else if (v->exact) {
        *p++=v->bytes==7 ? ALTORA_DATE : CELL_DECIMAL_INPUT;
        memcpy(p,v->exact,v->bytes); p+=v->bytes;
    } else if (v->text) {
        *p++=CELL_TEXT;
        memcpy(p,&v->bytes,4); p+=4;
        memcpy(p,v->text,v->bytes); p+=v->bytes;
    } else {
        *p++=CELL_NUMBER;
        memcpy(p,&v->number,8); p+=8;
    }
    return p;
}

static AltoraReason encode_inputs(const AltoraCell *values,uint32_t count,bool allow_date,bool allow_number,
                                  unsigned char **data,uint32_t *bytes) {
    // P supplies names only. Validate the wire representation before sending E.
    // At most 32 cells of 4005 bytes each fit comfortably in one frame.
    uint32_t size=4;
    for (uint32_t i=0;i<count;i++) {
        const AltoraCell *v=&values[i];
        size++;
        if (v->exact) {
            if (v->text || !((v->bytes==7 && allow_date) || (v->bytes==20 && allow_number)))
                return AR_TYPE_MISMATCH;
            if (v->is_null) continue;
            if (v->bytes==7) {
                if (!exact_date(NULL,7,v->exact)) return AR_INVALID_DATE;
            } else {
                // Check only the coefficient. All signed i32 input scales are legal.
                if (!exact_number(NULL,22,v->exact,38,0,false)) return AR_DECIMAL_PRECISION;
            }
            size+=v->bytes;
        } else if (v->is_null) {
            continue;
        } else if (!v->text) {
            if (v->bytes) return AR_TYPE_MISMATCH;
            size+=8;
        } else if (v->bytes) {
            if (v->bytes>MAX_TEXT) return AR_STRING_LENGTH;
            if (!valid_text(v->text,v->bytes)) return AR_BAD_ENCODING;
            size+=4+v->bytes;
        }
    }
    unsigned char *buf=malloc(size);
    if (!buf) return AR_MEMORY;
    memcpy(buf,&count,4);
    unsigned char *p=buf+4;
    for (uint32_t i=0;i<count;i++) p=write_cell(p,&values[i]);
    *data=buf;
    *bytes=size;
    return AR_OK;
}

// SELECT and DML share the scalar encoding but have different reply kinds.
static AltoraReason execute_inputs(AltoraClient *c,const AltoraCell *values,uint32_t count,
                                   uint64_t *affected) {
    if (!c || count>32 || (count && !values)) return AR_INPUT;
    AltoraConnection *connection=c->connection;
    if (!connection || connection->socket==INVALID_SOCKET) return AR_CLOSED;
    if (connection->version<V6) return AR_UNSUPPORTED;
    if (affected) {
        if (c->meta.kind<ALTORA_INSERT || c->meta.kind>ALTORA_DELETE) return AR_UNSUPPORTED;
    } else if (c->meta.kind!=ALTORA_SELECT) return AR_UNSUPPORTED;

    unsigned char *buf;
    uint32_t size;
    bool allow_date=altora_date_input_enabled(connection->version,connection->extensions,c->meta.kind);
    AltoraReason err=count!=c->meta.nparams ? AR_BIND_COUNT :
                     encode_inputs(values,count,allow_date,connection->version>=V10,&buf,&size);
    if (err) return affected ? err : reject_select(c,err);
    if (!affected) {
        err=execute_cursor(c,buf,size);
    } else {
        unsigned char reply[9];
        uint32_t n;
        err=rpc(connection,'E',c->plan,buf,size,reply,sizeof(reply),&n);
        if (!err) {
            if (n!=sizeof(reply) || reply[0]!=RESULT_COUNT) err=poison(connection,AR_PROTOCOL);
            else memcpy(affected,reply+1,8);
        }
    }
    SecureZeroMemory(buf,size);
    free(buf);
    return err;
}

AltoraReason altora_execute_select(AltoraClient *c,const AltoraCell *values,uint32_t count) {
    return execute_inputs(c,values,count,NULL);
}

AltoraReason altora_execute_dml(AltoraClient *c,const AltoraCell *values,uint32_t count,
                                uint64_t *affected) {
    if (!affected) return AR_INPUT;
    return execute_inputs(c,values,count,affected);
}

static int read_cell(const unsigned char **src,const unsigned char *end,uint32_t width,
                     int allow_empty,int validate,AltoraCell *cell) {
    const unsigned char *p=*src;
    if (p==end) return 0;
    unsigned tag=*p++;
    *cell=(AltoraCell){0};
    if (tag==CELL_NULL) {
        cell->is_null=1;
    } else if (!width) {
        if (tag!=CELL_NUMBER || end-p<8) return 0;
        memcpy(&cell->number,p,8); p+=8;
    } else {
        if (tag!=CELL_TEXT || end-p<4) return 0;
        memcpy(&cell->bytes,p,4); p+=4;
        if ((!cell->bytes && !allow_empty) || cell->bytes>width || cell->bytes>(uint32_t)(end-p))
            return 0;
        if (validate && !valid_text(p,cell->bytes)) return 0;
        cell->text=p;
        p+=cell->bytes;
    }
    *src=p;
    return 1;
}

static uint32_t number_bytes(int64_t value) {
    return value<INT32_MIN || value>INT32_MAX ? 8 : 4;
}

// All variable lengths are bounded before addition. Even 32 maximum-size
// slots cannot overflow a Win32 size, but can exceed the protocol frame.
static AltoraReason block_sizes(const AltoraMeta *m,const AltoraBind *binds,uint32_t count,
                                uint32_t *request,uint32_t *response) {
    if (!m || count>32 || (count && !binds)) return AR_INPUT;
    if (m->kind!=ALTORA_BLOCK) return AR_UNSUPPORTED;
    if (count!=m->nparams) return AR_BIND_COUNT;
    *request=4;  // bind count
    *response=5; // outcome and output count
    for (uint32_t i=0;i<m->nparams;i++) {
        const AltoraBind *b=&binds[i];
        uint32_t width=m->param_bytes[i],required=width ? 0 : 4;
        if (m->direction[i]<ALTORA_IN || m->direction[i]>ALTORA_IN_OUT ||
            (width && width!=MAX_BLOCK_TEXT)) return AR_METADATA;
        if (b->direction!=m->direction[i]) return AR_BIND_DIRECTION;
        *request+=1;
        if (b->direction!=ALTORA_OUT) {
            const AltoraCell *v=&b->value;
            if (v->exact) return AR_TYPE_MISMATCH;
            *request+=1;
            if (!v->is_null) {
                if ((v->text!=NULL)!=(width!=0) || (!width && v->bytes)) return AR_TYPE_MISMATCH;
                if (width) {
                    if (v->bytes>width) return AR_STRING_LENGTH;
                    if (!valid_text(v->text,v->bytes)) return AR_BAD_ENCODING;
                    required=v->bytes;
                    if (v->bytes) *request+=4+v->bytes;
                } else {
                    required=number_bytes(v->number);
                    *request+=8;
                }
            }
        }
        if (b->direction!=ALTORA_IN) {
            if (b->capacity<required) return AR_OUT_CAPACITY;
            *request+=4;
            *response+=width ? 5+(b->capacity<width ? b->capacity : width) : 9;
        }
    }
    // Command/status and request ID on both legs, plus a plan ID on E.
    return *request>MAX_FRAME-17 || *response>MAX_FRAME-9 ? AR_FRAME_SIZE : AR_OK;
}

AltoraReason altora_check_block(const AltoraMeta *m,const AltoraBind *binds,uint32_t count) {
    uint32_t request,response;
    return block_sizes(m,binds,count,&request,&response);
}

static void write_block(unsigned char *p,const AltoraBind *binds,uint32_t count) {
    memcpy(p,&count,4); p+=4;
    for (uint32_t i=0;i<count;i++) {
        const AltoraBind *b=&binds[i];
        *p++=(unsigned char)b->direction;
        if (b->direction!=ALTORA_OUT) p=write_cell(p,&b->value);
        if (b->direction!=ALTORA_IN) {
            memcpy(p,&b->capacity,4); p+=4;
        }
    }
}

static int read_block(const AltoraMeta *m,const AltoraBind *binds,const unsigned char *p,
                      uint32_t n,AltoraCell *output) {
    const unsigned char *end=p+n;
    if (n<5 || *p++!=RESULT_BLOCK) return 0;
    uint32_t remaining;
    memcpy(&remaining,p,4); p+=4;
    for (uint32_t i=0;i<m->nparams;i++) {
        if (m->direction[i]==ALTORA_IN) continue;
        AltoraCell *v=&output[i];
        uint32_t width=m->param_bytes[i];
        if (!remaining || !read_cell(&p,end,width,1,1,v)) return 0;
        if (!v->is_null && (width ? v->bytes : number_bytes(v->number))>binds[i].capacity)
            return 0;
        remaining--;
    }
    return !remaining && p==end;
}

AltoraReason altora_execute_block(AltoraClient *c,AltoraBind *binds,uint32_t count) {
    if (!c || (count && !binds)) return AR_INPUT;
    AltoraConnection *connection=c->connection;
    if (!connection || connection->socket==INVALID_SOCKET) return AR_CLOSED;
    uint32_t request,response,n;
    AltoraReason err=block_sizes(&c->meta,binds,count,&request,&response);
    if (err) return err;

    // Allocate before E. Keep the previous text alive for IN OUT and on any
    // failure. rpc finishes sending before receiving into the same buffer.
    uint32_t capacity=request>response ? request : response;
    unsigned char *buf=malloc(capacity);
    if (!buf) return AR_MEMORY;
    write_block(buf,binds,count);
    err=rpc(connection,'E',c->plan,buf,request,buf,response,&n);
    AltoraCell output[32];
    if (!err && !read_block(&c->meta,binds,buf,n,output)) err=poison(connection,AR_PROTOCOL);
    if (err) {
        SecureZeroMemory(buf,capacity);
        free(buf);
        return err;
    }
    if (request>n) SecureZeroMemory(buf+n,request-n);
    release_batch(c);
    c->batch=buf;
    c->used=n;
    for (uint32_t i=0;i<count;i++)
        if (c->meta.direction[i]!=ALTORA_IN) binds[i].value=output[i];
    return AR_OK;
}

// Validate the whole batch before publishing any cells to the caller.
static AltoraReason decode(const AltoraClient *c,uint32_t count,AltoraCell *cells,int64_t *numbers,
                           int require_numbers) {
    const unsigned char *p=c->batch+4,*end=c->batch+c->used;
    AltoraReason result=AR_OK;
    for (uint32_t row=0;row<count;row++) {
        for (uint32_t col=0;col<c->meta.ncols;col++) {
            const AltoraColumn *d=&c->meta.result[col];
            AltoraCell cell={0};
            if (p==end) return AR_PROTOCOL;
            if (*p==CELL_NULL) {
                if (d->nullability==1 || (d->tag==ALTORA_INTEGER && c->connection->version<V6))
                    return AR_PROTOCOL;
                cell.is_null=1;
                p++;
                if (require_numbers) result=AR_TYPE_MISMATCH;
            } else if (d->tag==ALTORA_DECIMAL || d->tag==ALTORA_DATE) {
                if (*p++!=d->tag || (uint32_t)(end-p)<d->wire_bytes) return AR_PROTOCOL;
                if (!cells && !(d->tag==ALTORA_DECIMAL
                    ? exact_number(NULL,22,p,d->precision,d->scale,false)
                    : exact_date(NULL,7,p))) return AR_PROTOCOL;
                cell.exact=p;
                p+=d->wire_bytes;
            } else if (!read_cell(&p,end,c->meta.column_bytes[col],0,!cells,&cell)) {
                return AR_PROTOCOL;
            }
            if (cells) *cells++=cell;
            if (numbers) *numbers++=cell.number;
        }
    }
    return p==end ? result : AR_PROTOCOL;
}

static AltoraReason fetch(AltoraClient *c,uint32_t limit,AltoraCell *cells,int64_t *numbers,
                          uint32_t *received) {
    if (!received) return AR_INPUT;
    *received=0;
    if (!c || !limit || limit>1024 || (!cells && !numbers)) return AR_INPUT;
    AltoraConnection *connection=c->connection;
    if (!connection || connection->socket==INVALID_SOCKET) return AR_CLOSED;
    if (connection->version>=V3 && !c->cursor) return AR_NO_CURSOR;
    if (numbers) {
        for (uint32_t i=0;i<c->meta.ncols;i++) if (c->meta.result[i].tag!=ALTORA_INTEGER) return AR_TYPE_MISMATCH;
    }
    release_batch(c);
    // At most 1024 rows x 32 columns x 4005 bytes, capped at one frame minus its envelope.
    uint32_t capacity=4+limit*c->row_size;
    uint32_t max=MAX_FRAME-(connection->version>=V3 ? 9 : 1);
    if (capacity>max) capacity=max;
    c->batch=malloc(capacity);
    if (!c->batch) return AR_MEMORY;
    AltoraReason err=rpc(connection,'F',c->cursor,&limit,4,c->batch,capacity,&c->used);
    if (err==AR_NO_CURSOR || err==AR_FRAME_SIZE) c->cursor=0;
    if (!err) {
        uint32_t count=0;
        if (c->used>=4) memcpy(&count,c->batch,4);
        err=c->used<4 || count>limit ? AR_PROTOCOL : decode(c,count,NULL,NULL,numbers!=NULL);
        if (err==AR_PROTOCOL) poison(connection,err);
        if (!err) {
            decode(c,count,cells,numbers,0);
            *received=count;
        }
    }
    if (err || numbers || !*received) release_batch(c);
    return err;
}

AltoraReason altora_fetch_cells(AltoraClient *c,uint32_t limit,AltoraCell *rows,uint32_t *received) {
    return fetch(c,limit,rows,NULL,received);
}

AltoraReason altora_fetch(AltoraClient *c,uint32_t limit,int64_t *rows,uint32_t *received) {
    return fetch(c,limit,NULL,rows,received);
}
