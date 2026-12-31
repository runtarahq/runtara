// The guest's one stream out: the host origin, a socket its shim holds the
// other end of and relays to the run channel. The guest opens it as
// /runtara/host-origin; the launcher is told of it in RUNTARA_KVM_HOST_ORIGIN_FD
// and never discovers it through a guest path or the guest's environment.
//
// Derived from Fenders' runtime/native/lifecycle.inc (Apache-2.0; see NOTICE).
static int host_origin_fd=-1;
// Held while a virtual thread starts or ends (threads.inc).
static pthread_mutex_t threads_lock=PTHREAD_MUTEX_INITIALIZER;
static void host_origin_start(void) {
    const char *value=getenv("RUNTARA_KVM_HOST_ORIGIN_FD");if(!value)return;
    char *end;long fd=strtol(value,&end,10);int actual;socklen_t size=sizeof(actual);
    if(!*value || *end || fd<3 || fd>INT_MAX || getsockopt(fd,SOL_SOCKET,SO_TYPE,&actual,&size) || actual!=SOCK_STREAM) {
        fprintf(DIAGNOSTICS,"invalid inherited host-origin socket\n");exit(2);
    }
    // The launcher runs no other program; none inherits it if it ever did.
    fcntl((int)fd,F_SETFD,FD_CLOEXEC);
    host_origin_fd=(int)fd;
}
