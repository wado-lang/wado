// Temporary: a child reads its terminal from the background and stops; the
// parent hands it the terminal and continues it `delay` microseconds later.
// Counts the children whose read then never returns, and what frees them.
// Usage: ttin DELAY_US SECONDS
#define _XOPEN_SOURCE 700
#define _DARWIN_C_SOURCE
#define _DEFAULT_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <termios.h>
#include <time.h>
#include <unistd.h>

static void check(int ok, const char *what) {
    if (!ok) { perror(what); _exit(2); }
}

// Whether the child ends within `ms`, reaping it.
static int ends(pid_t pid, int ms, int *status) {
    for (int waited = 0; waited < ms * 10; waited++) {
        if (waitpid(pid, status, WNOHANG) == pid) return 1;
        usleep(100);
    }
    return 0;
}

int main(int argc, char **argv) {
    // A negative delay is random, up to its magnitude. A third argument runs a
    // shell's `read` rather than a plain one.
    check(argc >= 3, "usage");
    int delay = atoi(argv[1]), shell = argc > 3;
    time_t end = time(NULL) + atoi(argv[2]);
    int master = posix_openpt(O_RDWR | O_NOCTTY);
    check(master >= 0 && grantpt(master) == 0 && unlockpt(master) == 0, "pty");
    char *name = ptsname(master);
    pid_t leader = fork();
    if (leader != 0) {
        int status;
        waitpid(leader, &status, 0);
        return WIFEXITED(status) ? WEXITSTATUS(status) : 3;
    }
    check(setsid() > 0, "setsid");
    int tty = open(name, O_RDWR);
    check(tty >= 0, "open slave");
#ifdef TIOCSCTTY
    ioctl(tty, TIOCSCTTY, 0);
#endif
    struct termios mode;
    check(tcgetattr(tty, &mode) == 0, "tcgetattr");
    mode.c_lflag &= ~(tcflag_t)ECHO;
    check(tcsetattr(tty, TCSANOW, &mode) == 0, "tcsetattr");
    sigset_t ttou;
    sigemptyset(&ttou);
    sigaddset(&ttou, SIGTTOU);
    long runs = 0, stops = 0, hangs = 0, freed[4] = {0}, stuck = 0, bad = 0;
    while (time(NULL) < end && hangs < 40) {
        runs++;
        check(write(master, "line\n", 5) == 5, "write");
        pid_t pid = fork();
        if (pid == 0) {
            setpgid(0, 0);
            if (shell) {
                dup2(tty, 0);
                execl("/bin/sh", "sh", "-c", "read line && test \"$line\" = line", (char *)NULL);
                _exit(9);
            }
            char buf[16];
            ssize_t n;
            do n = read(tty, buf, sizeof buf); while (n < 0 && errno == EINTR);
            _exit(n == 5 ? 0 : 1);
        }
        setpgid(pid, pid);
        siginfo_t info;
        memset(&info, 0, sizeof info);
        check(waitid(P_PID, (id_t)pid, &info, WEXITED | WSTOPPED | WNOWAIT) == 0, "waitid");
        int status = 0;
        if (info.si_code == CLD_STOPPED) {
            stops++;
            waitid(P_PID, (id_t)pid, &info, WSTOPPED | WNOHANG);
            sigprocmask(SIG_BLOCK, &ttou, NULL);
            check(tcsetpgrp(tty, pid) == 0, "tcsetpgrp");
            int wait = delay < 0 ? rand() % -delay : delay;
            if (wait) usleep((useconds_t)wait);
            killpg(pid, SIGCONT);
        }
        if (!ends(pid, 1500, &status)) {
            int pending = -1;
            ioctl(tty, FIONREAD, &pending);
            int free = 0, first = (int)(hangs % 4);
            hangs++;
            for (int i = 0; i < 4 && !free; i++) {
                int remedy = (first + i) % 4;
                if (remedy == 0) killpg(pid, SIGCONT);
                if (remedy == 1) check(write(master, "more\n", 5) == 5, "write");
                if (remedy == 2) { killpg(pid, SIGTTIN); usleep(20000); killpg(pid, SIGCONT); }
                if (remedy == 3) { killpg(pid, SIGSTOP); usleep(20000); killpg(pid, SIGCONT); }
                free = ends(pid, 300, &status);
                if (free) freed[remedy]++;
                printf("  hang %ld: pending=%d remedy %d %s\n", hangs, pending, remedy,
                       free ? "freed it" : "did nothing");
            }
            if (!free) { stuck++; killpg(pid, SIGKILL); waitpid(pid, &status, 0); status = 0; }
        }
        if (status != 0) bad++;
        check(tcsetpgrp(tty, getpgrp()) == 0, "take back");
        tcflush(tty, TCIFLUSH);
    }
    printf("delay=%d runs=%ld stops=%ld hangs=%ld bad=%ld "
           "freed{cont=%ld input=%ld ttin+cont=%ld stop+cont=%ld} never=%ld\n",
           delay, runs, stops, hangs, bad, freed[0], freed[1], freed[2], freed[3], stuck);
    fflush(stdout);
    _exit(0);
}
