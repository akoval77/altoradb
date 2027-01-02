#define _POSIX_C_SOURCE 200809L
#include "package-loopback.h"
#include <errno.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

enum { FRAME_LIMIT=1<<20, NS_PER_MS=1000000 };

static int64_t now(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC,&t)) return -1;
    return (int64_t)t.tv_sec*1000000000+t.tv_nsec;
}

static int start(PackageLoopback *c) {
    int64_t t=now();
    if (t<0) return 0;
    c->deadline=t+(int64_t)c->timeout_ms*NS_PER_MS;
    return 1;
}

static int ready(PackageLoopback *c,short events) {
    struct pollfd p={.fd=c->fd,.events=events};
    for (;;) {
        int64_t t=now();
        if (t<0 || t>=c->deadline) return 0;
        int ms=(int)((c->deadline-t+NS_PER_MS-1)/NS_PER_MS);
        int result=poll(&p,1,ms);
        if (result<0 && errno==EINTR) continue;
        t=now();
        return result>0 && t>=0 && t<c->deadline && (p.revents&events);
    }
}

// Nonblocking sockets keep both directions under the same absolute deadline.
static int transfer(PackageLoopback *c,const uint8_t *out,uint8_t *in,uint32_t size) {
    uint32_t done=0;
    while (done<size) {
        if (!ready(c,out ? POLLOUT : POLLIN)) return 0;
        ssize_t n=out ? send(c->fd,out+done,size-done,MSG_NOSIGNAL)
                      : recv(c->fd,in+done,size-done,0);
        if (n<0 && (errno==EINTR || errno==EAGAIN || errno==EWOULDBLOCK)) continue;
        if (n<=0) return 0;
        done+=(uint32_t)n;
    }
    int64_t t=now();
    return t>=0 && t<c->deadline;
}

static PackageStatus response(PackageLoopback *c,const uint8_t *id,uint8_t *reply,
                              uint32_t capacity,uint32_t *length) {
    uint8_t header[9];
    if (!transfer(c,NULL,header,4)) return PACKAGE_TRANSPORT;
    uint32_t size=0;
    for (unsigned i=0;i<4;i++) size|=(uint32_t)header[i]<<(8*i);
    uint32_t prefix=id ? 9 : 1;
    if (size<prefix || size>FRAME_LIMIT) return PACKAGE_PROTOCOL;
    if (!transfer(c,NULL,header,prefix)) return PACKAGE_TRANSPORT;
    if (id && memcmp(header+1,id,8)) return PACKAGE_PROTOCOL;
    size-=prefix;
    if (header[0]==1) {
        uint8_t code[PACKAGE_CODE_MAX];
        if (!size || size>sizeof(code)) return PACKAGE_PROTOCOL;
        if (!transfer(c,NULL,code,size)) return PACKAGE_TRANSPORT;
        if (!package_code_valid(code,size)) return PACKAGE_PROTOCOL;
        memcpy(c->error,code,size);
        c->error[size]=0;
        return !id && !strcmp(c->error,"BAD_VERSION") ? PACKAGE_BAD_VERSION : PACKAGE_REJECTED;
    }
    if (header[0] || size>capacity) return PACKAGE_PROTOCOL;
    if (!transfer(c,NULL,reply,size)) return PACKAGE_TRANSPORT;
    *length=size;
    return PACKAGE_OK;
}

static PackageStatus exchange(void *context,uint8_t op,const uint8_t *request,
                              uint32_t size,uint8_t *reply,uint32_t capacity,
                              uint32_t *length) {
    PackageLoopback *c=context;
    c->error[0]=0;
    if (c->fd<0) return PACKAGE_TRANSPORT;
    uint8_t header[13];
    uint32_t prefix=op=='H' ? 1 : 9;
    if (size>FRAME_LIMIT-prefix) return PACKAGE_INPUT;
    for (unsigned i=0;i<4;i++) header[i]=(uint8_t)((size+prefix)>>(8*i));
    header[4]=op;
    if (op=='G' || op=='P' || op=='E' || op=='F' || op=='X' || op=='R' || op=='T') {
        if (!c->session || c->last==UINT64_MAX) return PACKAGE_PROTOCOL;
        if (!start(c)) return PACKAGE_TRANSPORT;
        ++c->last;
        for (unsigned i=0;i<8;i++) header[5+i]=(uint8_t)(c->last>>(8*i));
    } else if (op!='H' || c->session) return PACKAGE_PROTOCOL;
    if (!transfer(c,header,NULL,4+prefix) || !transfer(c,request,NULL,size)) return PACKAGE_TRANSPORT;
    return response(c,op=='H' ? NULL : header+5,reply,capacity,length);
}

static void close_channel(void *context) {
    PackageLoopback *c=context;
    if (c->fd>=0) close(c->fd);
    c->fd=-1;
    c->session=0;
    block_disconnect(&c->blocks);
    dictionary_disconnect(&c->blocks);
}

PackageStatus package_rollback(PackageLoopback *c) {
    if (!c || !c->session) return PACKAGE_INPUT;
    const uint8_t sql[]="rollback";
    uint8_t reply;
    uint32_t length=0;
    PackageStatus status=exchange(c,'T',sql,sizeof(sql)-1,&reply,0,&length);
    if (status==PACKAGE_OK && length) status=PACKAGE_PROTOCOL;
    if (status==PACKAGE_PROTOCOL || status==PACKAGE_TRANSPORT) close_channel(c);
    return status;
}

void package_disconnect(PackageLoopback *c) {
    if (c) close_channel(c);
}

PackageStatus package_connect(PackageLoopback *c,uint16_t port,int timeout_ms) {
    if (!c) return PACKAGE_INPUT;
    *c=(PackageLoopback){.wire={c,exchange,close_channel,&c->blocks},
                         .blocks={c,&c->session,c->error,NULL,NULL},.fd=-1,.timeout_ms=timeout_ms};
    if (!port || timeout_ms<=0) return PACKAGE_INPUT;
    if (!start(c)) return PACKAGE_TRANSPORT;
    c->fd=socket(AF_INET,SOCK_STREAM|SOCK_NONBLOCK|SOCK_CLOEXEC,0);
    if (c->fd<0) return PACKAGE_TRANSPORT;
    struct sockaddr_in address={.sin_family=AF_INET,.sin_port=htons(port),
                                .sin_addr={.s_addr=htonl(INADDR_LOOPBACK)}};
    int on=1;
    if (setsockopt(c->fd,IPPROTO_TCP,TCP_NODELAY,&on,sizeof(on))) goto failed;
    if (connect(c->fd,(struct sockaddr *)&address,sizeof(address))) {
        if (errno!=EINPROGRESS || !ready(c,POLLOUT)) goto failed;
        int error;
        socklen_t size=sizeof(error);
        if (getsockopt(c->fd,SOL_SOCKET,SO_ERROR,&error,&size) || error) goto failed;
    }
    PackageHello hello;
    PackageStatus status=package_hello(&c->wire,&hello);
    c->session=hello.session;
    package_forget(&hello);
    return status;
failed:
    close_channel(c);
    return PACKAGE_TRANSPORT;
}
