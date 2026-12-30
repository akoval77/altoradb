// Private loopback pilot. One TCP stream per statement. Never log wire data.
#define _WIN32_WINNT 0x0A00
#include <winsock2.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "altora_client.h"

#ifndef __i386__
#error The pilot encodes little-endian Win32 integers.
#endif

enum { VERSION=2, MAX_FRAME=1<<20, MAX_TEXT=4000, CELL_NULL=0, CELL_NUMBER=1, CELL_TEXT=2 };

struct AltoraClient {
    SOCKET socket;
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

void altora_close(AltoraClient *c) {
    if (!c) return;
    if (c->socket!=INVALID_SOCKET) closesocket(c->socket);
    release_batch(c);
    free(c);
    WSACleanup();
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
    REASON(NO_CURSOR), REASON(UNKNOWN_OPCODE), REASON(TYPE_MISMATCH), REASON(STRING_LENGTH)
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

static AltoraReason poison(AltoraClient *c,AltoraReason reason) {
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
static AltoraReason rpc(AltoraClient *c,unsigned char op,const void *request,uint32_t size,
                        void *response,uint32_t capacity,uint32_t *used) {
    uint32_t n=size+1;
    unsigned char status=0;
    SOCKET s=c->socket;
    if (s==INVALID_SOCKET) return AR_CLOSED;
    if (!send_bytes(s,&n,4) || !send_bytes(s,&op,1) || !send_bytes(s,request,size)
        || !receive_bytes(s,&n,4)) return poison(c,AR_TRANSPORT);
    if (!n || n>MAX_FRAME) return poison(c,AR_PROTOCOL);
    if (!receive_bytes(s,&status,1)) return poison(c,AR_TRANSPORT);
    n--;
    if (status==1) {
        char code[40];
        if (!n || n>sizeof(code)) return poison(c,AR_PROTOCOL);
        if (!receive_bytes(s,code,n)) return poison(c,AR_TRANSPORT);
        return rejection(code,n);
    }
    if (status || n>capacity) return poison(c,AR_PROTOCOL);
    if (!receive_bytes(s,response,n)) return poison(c,AR_TRANSPORT);
    *used=n;
    return AR_OK;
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

AltoraReason altora_prepare_typed(AltoraClient **out,uint16_t port,const unsigned char *sql,
                           uint32_t bytes,AltoraMeta *meta) {
    *out=NULL;
    if (!port || !sql || !bytes || bytes>65536) return AR_INPUT;
    WSADATA w;
    if (WSAStartup(MAKEWORD(2,2),&w)) return AR_WSA;
    AltoraClient *c=calloc(1,sizeof(*c));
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
    unsigned char version=VERSION,buf[2*(4+32*31)+32*4];
    uint32_t n;
    err=rpc(c,'H',&version,1,buf,1,&n);
    if (err) goto fail;
    if (n!=1 || buf[0]!=version) {err=AR_VERSION;goto fail;}
    err=rpc(c,'P',sql,bytes,buf,sizeof(buf),&n);
    if (err) goto fail;
    const unsigned char *p=buf;
    if (!names(&p,buf+n,&meta->ncols,meta->columns) || !meta->ncols ||
        !names(&p,buf+n,&meta->nparams,meta->params) || buf+n-p!=4*(int)meta->ncols) {
        err=AR_METADATA;goto fail;
    }
    c->columns=meta->ncols;
    for (uint32_t i=0;i<c->columns;i++) {
        uint32_t width;
        memcpy(&width,p,4); p+=4;
        if (width>MAX_TEXT) {err=AR_METADATA;goto fail;}
        c->column_bytes[i]=meta->column_bytes[i]=width;
        c->row_size+=width ? 5+width : 9;
    }
    *out=c;
    return AR_OK;
fail:
    altora_close(c);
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
    unsigned char buf[4+32*8];
    memcpy(buf,&count,4);
    if (count) memcpy(buf+4,values,count*8);
    uint32_t n;
    return rpc(c,'E',buf,4+count*8,NULL,0,&n);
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
    *received=0;
    if (!c || !limit || limit>1024 || (!cells && !numbers)) return AR_INPUT;
    if (numbers) {
        for (uint32_t i=0;i<c->columns;i++) if (c->column_bytes[i]) return AR_TYPE_MISMATCH;
    }
    release_batch(c);
    // At most 1024 rows x 32 columns x 4005 bytes, capped at one frame minus status.
    uint32_t capacity=4+limit*c->row_size;
    if (capacity>=MAX_FRAME) capacity=MAX_FRAME-1;
    c->batch=malloc(capacity);
    if (!c->batch) return AR_MEMORY;
    AltoraReason err=rpc(c,'F',&limit,4,c->batch,capacity,&c->used);
    if (!err) {
        uint32_t count=0;
        if (c->used>=4) memcpy(&count,c->batch,4);
        if (c->used<4 || count>limit || !decode(c,count,NULL,NULL)) err=poison(c,AR_PROTOCOL);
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
