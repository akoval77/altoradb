// Test executable only. The single-threaded client arms this observer
// for one synchronous Commit. No SQL, frame or reply is retained.
#include "package-api.h"
#include <errno.h>
#include <sys/socket.h>

int __real_connect(int fd,const struct sockaddr *addr,socklen_t n);
ssize_t __real_send(int fd,const void *data,size_t n,int flags);
ssize_t __real_recv(int fd,void *data,size_t n,int flags);

enum { REQUEST=19, RESPONSE=13 };
static struct {
    int armed,failed,fd;
    unsigned sent,received;
    uint64_t id;
} loss;

static int unexpected(void) {
    loss.failed=1;
    errno=EIO;
    return -1;
}

int __wrap_connect(int fd,const struct sockaddr *addr,socklen_t n) {
    if (loss.armed) return unexpected();
    return __real_connect(fd,addr,n);
}

ssize_t __wrap_send(int fd,const void *data,size_t n,int flags) {
    if (!loss.armed) return __real_send(fd,data,n,flags);
    if (loss.fd<0) loss.fd=fd;
    if (fd!=loss.fd || !n || n>REQUEST-loss.sent) return unexpected();

    // Check exactly [15 little-endian, T, request ID, commit], even when
    // the header or payload is split across several writes.
    const uint8_t *p=data;
    static const uint8_t header[]={15,0,0,0,'T'};
    for (size_t i=0;i<n;i++) {
        size_t at=loss.sent+i;
        if (at<5 && p[i]!=header[at]) return unexpected();
        if (at>=13 && p[i]!="commit"[at-13]) return unexpected();
    }
    ssize_t sent=__real_send(fd,data,n,flags);
    for (ssize_t i=0;i<sent;i++) {
        unsigned at=loss.sent++;
        if (at>=5 && at<13) loss.id|=(uint64_t)p[i]<<(8*(at-5));
    }
    return sent;
}

ssize_t __wrap_recv(int fd,void *data,size_t n,int flags) {
    if (!loss.armed) return __real_recv(fd,data,n,flags);
    if (fd!=loss.fd || loss.sent!=REQUEST || !loss.id || loss.received==RESPONSE)
        return unexpected();

    // Consume the actual success frame in short reads. Withhold the
    // final chunk only after matching status, size and the entire ID.
    ssize_t got=__real_recv(fd,data,n<3 ? n : 3,flags);
    uint8_t *p=data;
    for (ssize_t i=0;i<got;i++) {
        unsigned at=loss.received++;
        if (at>=RESPONSE) return unexpected();
        uint8_t expected=at==0 ? 9 : at<5 ? 0 : (uint8_t)(loss.id>>(8*(at-5)));
        if (p[i]!=expected) return unexpected();
    }
    if (loss.received!=RESPONSE) return got;
    for (ssize_t i=0;i<got;i++) p[i]=0;
    return 0;
}

int package_test_lose_commit(PackageSession *session) {
    static int used;
    if (used) return 0;
    used=1;
    loss.fd=-1;
    loss.armed=1;
    PackageTxResult result=package_session_commit(session);
    loss.armed=0;
    loss.id=0;
    PackageCommand *command=NULL;
    return !loss.failed && loss.sent==REQUEST && loss.received==RESPONSE &&
           result.status==PACKAGE_TRANSPORT && result.uncertain && !result.code[0] &&
           package_command_create(session,&command)==PACKAGE_INPUT;
}
