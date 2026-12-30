// Private loopback pilot. One TCP stream per connection. Never log wire data.
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "altora_client.h"

#ifndef __i386__
#error The pilot encodes little-endian Win32 integers.
#endif

enum { V2=2, V3=3, MAX_FRAME=1<<20, MAX_TEXT=4000, CELL_NULL=0, CELL_NUMBER=1, CELL_TEXT=2 };

struct AltoraConnection {
    SOCKET socket;
    unsigned char version;
    uint64_t last_request;
    AltoraClient *statements;
};

struct AltoraClient {
    AltoraConnection *connection;
    AltoraClient *next;
    uint64_t plan, cursor;
    uint32_t columns, column_bytes[32], row_size;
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
    REASON(CANCELLED), REASON(NO_ENTROPY), REASON(ID_EXHAUSTED)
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

static AltoraReason poison(AltoraConnection *c,AltoraReason reason) {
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

static int receive_bytes(SOCKET s,void *data,uint32_t n) {
    char *p=data;
    while (n) {
        int k=recv(s,p,(int)n,0);
        if (k<=0) return 0;
        p+=k; n-=(uint32_t)k;
    }
    return 1;
}

// Receive only into a buffer sized by the caller, never by the peer.
// After the v3 handshake, prefix every request with its ID and, where
// applicable, the nonzero statement/cursor ID. Never retry a partial RPC.
static AltoraReason rpc(AltoraConnection *c,unsigned char op,uint64_t target,
                        const void *request,uint32_t size,void *response,uint32_t capacity,uint32_t *used) {
    SOCKET s=c->socket;
    if (s==INVALID_SOCKET) return AR_CLOSED;
    uint64_t ids[2]={0,target};
    uint32_t prefix=0;
    if (c->version==V3) {
        if (c->last_request==UINT64_MAX) return poison(c,AR_ID_EXHAUSTED);
        ids[0]=++c->last_request;
        prefix=target ? 16 : 8;
    }
    uint32_t n=1+prefix+size;
    if (!send_bytes(s,&n,4) || !send_bytes(s,&op,1) || !send_bytes(s,ids,prefix) ||
        !send_bytes(s,request,size) || !receive_bytes(s,&n,4)) return poison(c,AR_TRANSPORT);
    if (!n || n>MAX_FRAME) return poison(c,AR_PROTOCOL);
    unsigned char status;
    if (!receive_bytes(s,&status,1)) return poison(c,AR_TRANSPORT);
    n--;
    if (prefix) {
        uint64_t id;
        if (n<8) return poison(c,AR_PROTOCOL);
        if (!receive_bytes(s,&id,8)) return poison(c,AR_TRANSPORT);
        if (id!=ids[0]) return poison(c,AR_PROTOCOL);
        n-=8;
    }
    if (status==1) {
        char code[40];
        if (!n || n>sizeof(code)) return poison(c,AR_PROTOCOL);
        if (!receive_bytes(s,code,n)) return poison(c,AR_TRANSPORT);
        if (prefix) {
            for (uint32_t i=0;i<n;i++)
                if (code[i]!='_' && (code[i]<'A' || code[i]>'Z')) return poison(c,AR_PROTOCOL);
        }
        AltoraReason err=rejection(code,n);
        return err==AR_BAD_REQUEST_ID ? poison(c,err) : err;
    }
    if (status || n>capacity) return poison(c,AR_PROTOCOL);
    if (!receive_bytes(s,response,n)) return poison(c,AR_TRANSPORT);
    *used=n;
    return AR_OK;
}

static AltoraReason close_id(AltoraConnection *connection,unsigned char op,uint64_t id) {
    uint32_t n;
    return rpc(connection,op,id,NULL,0,NULL,0,&n);
}

AltoraReason altora_disconnect(AltoraConnection *connection) {
    if (!connection) return AR_INPUT;
    AltoraReason err=AR_OK;
    if (connection->version==V3) err=close_id(connection,'C',0);
    if (connection->socket!=INVALID_SOCKET) closesocket(connection->socket);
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

void altora_close(AltoraClient *c) {
    if (!c) return;
    AltoraConnection *connection=c->connection;
    if (connection) {
        if (connection->version==V2) altora_disconnect(connection);
        else {
            close_id(connection,'R',c->plan);
            AltoraClient **link=&connection->statements;
            while (*link!=c) link=&(*link)->next;
            *link=c->next;
        }
    }
    release_batch(c);
    free(c);
}

AltoraReason altora_close_cursor(AltoraClient *c) {
    if (!c) return AR_INPUT;
    if (!c->connection || c->connection->socket==INVALID_SOCKET) return AR_CLOSED;
    if (c->connection->version!=V3) return AR_UNSUPPORTED;
    if (!c->cursor) return AR_OK;
    AltoraReason err=close_id(c->connection,'X',c->cursor);
    if (!err) c->cursor=0;
    return err;
}

static int names(const unsigned char **p,const unsigned char *end,uint32_t *count,char out[][31]) {
    if (end-*p<4) return 0;
    memcpy(count,*p,4); *p+=4;
    if (*count>32) return 0;
    for (uint32_t i=0;i<*count;i++) {
        if (*p>=end) return 0;
        unsigned n=*(*p)++;
        if (!n || n>30 || end-*p<(int)n) return 0;
        for (unsigned j=0;j<n;j++) {
            unsigned char ch=(*p)[j];
            if (!(ch>='A' && ch<='Z') && !(j && (ch=='_' || (ch>='0' && ch<='9')))) return 0;
        }
        memcpy(out[i],*p,n); out[i][n]=0; *p+=n;
    }
    return 1;
}

static AltoraReason open_connection(AltoraConnection **out,uint16_t port,unsigned char version) {
    if (!out) return AR_INPUT;
    *out=NULL;
    if (!port) return AR_INPUT;
    WSADATA w;
    if (WSAStartup(MAKEWORD(2,2),&w)) return AR_WSA;
    AltoraConnection *c=calloc(1,sizeof(*c));
    if (!c) {WSACleanup();return AR_MEMORY;}
    SOCKET s=c->socket=socket(AF_INET,SOCK_STREAM,IPPROTO_TCP);
    struct sockaddr_in a={0};
    a.sin_family=AF_INET;
    a.sin_port=htons(port);
    a.sin_addr.s_addr=htonl(INADDR_LOOPBACK);
    DWORD timeout=5000;
    int one=1;
    AltoraReason err=AR_CONNECT;
    if (s==INVALID_SOCKET ||
        setsockopt(s,SOL_SOCKET,SO_RCVTIMEO,(const char *)&timeout,sizeof(timeout)) ||
        setsockopt(s,SOL_SOCKET,SO_SNDTIMEO,(const char *)&timeout,sizeof(timeout)) ||
        setsockopt(s,IPPROTO_TCP,TCP_NODELAY,(const char *)&one,sizeof(one)) ||
        connect(s,(struct sockaddr *)&a,sizeof(a))) goto fail;
    unsigned char hello[31]={0};
    uint32_t n;
    err=rpc(c,'H',0,&version,1,hello,version==V3 ? sizeof(hello) : 1,&n);
    if (!err && (n!=(version==V3 ? sizeof(hello) : 1) || hello[0]!=version)) err=AR_VERSION;
    if (!err && version==V3) {
        uint32_t features;
        uint64_t session;
        uint16_t control;
        memcpy(&features,hello+1,4);
        memcpy(&session,hello+5,8);
        memcpy(&control,hello+13,2);
        if ((features&3)!=3 || !session || !control) err=AR_VERSION;
    }
    SecureZeroMemory(hello,sizeof(hello)); // No cancellation channel in this client.
    if (err) goto fail;
    c->version=version;
    *out=c;
    return AR_OK;
fail:
    altora_disconnect(c);
    return err;
}

AltoraReason altora_connect(AltoraConnection **out,uint16_t port) {
    return open_connection(out,port,V3);
}

static int valid_id(const AltoraConnection *connection,uint64_t id,int cursor) {
    if (!id) return 0;
    for (AltoraClient *p=connection->statements;p;p=p->next)
        if (id==(cursor ? p->cursor : p->plan)) return 0;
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
    unsigned char buf[8+2*(4+32*31)+32*4];
    uint32_t n;
    AltoraReason err=rpc(connection,'P',0,sql,bytes,buf,sizeof(buf),&n);
    if (err) {free(c);return err;}
    const unsigned char *p=buf;
    if (connection->version==V3) {
        if (n>=8) memcpy(&c->plan,p,8);
        if (!valid_id(connection,c->plan,0)) {free(c);return poison(connection,AR_PROTOCOL);}
        p+=8;
    }
    if (!names(&p,buf+n,&meta->ncols,meta->columns) || !meta->ncols ||
        !names(&p,buf+n,&meta->nparams,meta->params) || buf+n-p!=4*(int)meta->ncols) {
        goto malformed;
    }
    c->columns=meta->ncols;
    for (uint32_t i=0;i<c->columns;i++) {
        uint32_t width;
        memcpy(&width,p,4); p+=4;
        if (width>MAX_TEXT) goto malformed;
        c->column_bytes[i]=meta->column_bytes[i]=width;
        c->row_size+=width ? 5+width : 9;
    }
    c->connection=connection;
    c->next=connection->statements;
    connection->statements=c;
    *out=c;
    return AR_OK;
malformed:
    free(c);
    return poison(connection,AR_METADATA);
}

AltoraReason altora_prepare_typed(AltoraClient **out,uint16_t port,const unsigned char *sql,
                                  uint32_t bytes,AltoraMeta *meta) {
    if (!out) return AR_INPUT;
    *out=NULL;
    if (!sql || !bytes || bytes>65536 || !meta) return AR_INPUT;
    AltoraConnection *connection;
    AltoraReason err=open_connection(&connection,port,V2);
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

AltoraReason altora_execute(AltoraClient *c,const int64_t *values,uint32_t count) {
    if (!c || count>32 || (count && !values)) return AR_INPUT;
    AltoraConnection *connection=c->connection;
    if (!connection || connection->socket==INVALID_SOCKET) return AR_CLOSED;
    unsigned char buf[4+32*8];
    memcpy(buf,&count,4);
    if (count) memcpy(buf+4,values,count*8);
    uint32_t n;
    uint64_t cursor;
    int multi=connection->version==V3;
    AltoraReason err=rpc(connection,'E',c->plan,buf,4+count*8,&cursor,multi ? 8 : 0,&n);
    if (err || !multi) {
        c->cursor=0;
        return err;
    }
    if (n!=8 || !valid_id(connection,cursor,1)) return poison(connection,AR_PROTOCOL);
    c->cursor=cursor;
    return AR_OK;
}

// Validate the whole batch before publishing any cells to the caller.
static int decode(const AltoraClient *c,uint32_t count,AltoraCell *cells,int64_t *numbers) {
    const unsigned char *p=c->batch+4,*end=c->batch+c->used;
    for (uint32_t row=0;row<count;row++) {
        for (uint32_t col=0;col<c->columns;col++) {
            if (p==end) return 0;
            unsigned tag=*p++;
            uint32_t width=c->column_bytes[col];
            AltoraCell cell={0};
            if (!width) {
                if (tag!=CELL_NUMBER || end-p<8) return 0;
                memcpy(&cell.number,p,8); p+=8;
            } else if (tag==CELL_NULL) {
                cell.is_null=1;
            } else {
                if (tag!=CELL_TEXT || end-p<4) return 0;
                memcpy(&cell.bytes,p,4); p+=4;
                if (!cell.bytes || cell.bytes>width || cell.bytes>(uint32_t)(end-p)) return 0;
                if (!cells && (memchr(p,0,cell.bytes) ||
                    !MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,(const char *)p,cell.bytes,NULL,0)))
                    return 0;
                cell.text=p;
                p+=cell.bytes;
            }
            if (cells) *cells++=cell;
            if (numbers) *numbers++=cell.number;
        }
    }
    return p==end;
}

static AltoraReason fetch(AltoraClient *c,uint32_t limit,AltoraCell *cells,int64_t *numbers,
                          uint32_t *received) {
    if (!received) return AR_INPUT;
    *received=0;
    if (!c || !limit || limit>1024 || (!cells && !numbers)) return AR_INPUT;
    AltoraConnection *connection=c->connection;
    if (!connection || connection->socket==INVALID_SOCKET) return AR_CLOSED;
    if (connection->version==V3 && !c->cursor) return AR_NO_CURSOR;
    if (numbers) {
        for (uint32_t i=0;i<c->columns;i++) if (c->column_bytes[i]) return AR_TYPE_MISMATCH;
    }
    release_batch(c);
    // At most 1024 rows x 32 columns x 4005 bytes, capped at one frame minus its envelope.
    uint32_t capacity=4+limit*c->row_size;
    uint32_t max=MAX_FRAME-(connection->version==V3 ? 9 : 1);
    if (capacity>max) capacity=max;
    c->batch=malloc(capacity);
    if (!c->batch) return AR_MEMORY;
    AltoraReason err=rpc(connection,'F',c->cursor,&limit,4,c->batch,capacity,&c->used);
    if (err==AR_NO_CURSOR || err==AR_FRAME_SIZE) c->cursor=0;
    if (!err) {
        uint32_t count=0;
        if (c->used>=4) memcpy(&count,c->batch,4);
        if (c->used<4 || count>limit || !decode(c,count,NULL,NULL)) err=poison(connection,AR_PROTOCOL);
        else {
            decode(c,count,cells,numbers);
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
