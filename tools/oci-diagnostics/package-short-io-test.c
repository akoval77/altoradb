// Force both system calls to return short counts on the actual loopback socket.
#include <sys/socket.h>

ssize_t __real_send(int fd,const void *data,size_t n,int flags);
ssize_t __real_recv(int fd,void *data,size_t n,int flags);

ssize_t __wrap_send(int fd,const void *data,size_t n,int flags) {
    return __real_send(fd,data,n<127 ? n : 127,flags);
}

ssize_t __wrap_recv(int fd,void *data,size_t n,int flags) {
    return __real_recv(fd,data,n<3 ? n : 3,flags);
}
