// The guest's descriptors: numbers 3 to 63, each naming a host descriptor the
// launcher holds. A call leases the descriptors it uses, so none is closed or
// reused beneath it by another guest thread (released in syscall_guest).
//
// Derived from Fenders' runtime/native/descriptors.inc (Apache-2.0; see NOTICE).
struct descriptor {int fd;unsigned refs;};
static struct descriptor *host_fds[64];
static _Thread_local struct descriptor *leases[128];
static _Thread_local unsigned lease_count;
static pthread_mutex_t fd_lock=PTHREAD_MUTEX_INITIALIZER;
static int guest_fd(int host) {
    int error=host<0?errno:ENOMEM;
    struct descriptor *desc=host<0?NULL:malloc(sizeof(*desc));
    if(!desc){if(host>=0)close(host);return -error;}
    // Whatever the guest asked for, a host descriptor is closed on exec: the
    // launcher runs no other program, and none may inherit a guest's files
    // if it ever did.
    fcntl(host,F_SETFD,FD_CLOEXEC);
    *desc=(struct descriptor){.fd=host,.refs=1};
    pthread_mutex_lock(&fd_lock);
    for(unsigned i=3;i<64;i++) if(!host_fds[i]) {host_fds[i]=desc;pthread_mutex_unlock(&fd_lock);return i;}
    pthread_mutex_unlock(&fd_lock);free(desc);close(host);return -EMFILE;
}
static void release_descriptor(struct descriptor *desc) {
    // Caller holds fd_lock. A descriptor cannot be reused beneath a concurrent syscall.
    if(!--desc->refs){close(desc->fd);free(desc);}
}
static struct descriptor *lease_descriptor(uint64_t fd) {
    pthread_mutex_lock(&fd_lock);struct descriptor *desc=fd<64?host_fds[fd]:NULL;
    if(!desc || lease_count==128){pthread_mutex_unlock(&fd_lock);return NULL;}
    ++desc->refs;leases[lease_count++]=desc;pthread_mutex_unlock(&fd_lock);return desc;
}
static int host_fd(uint64_t fd) {
    struct descriptor *desc=lease_descriptor(fd);return desc?desc->fd:-1;
}
static int guest_duplicate(uint64_t guest,int command) {
    int fd=host_fd(guest);if(fd<0)return -EBADF;
    return guest_fd(fcntl(fd,command,3));
}
