// Temporary: what each kind of thread looks like once its process stopped.
#include <fcntl.h>
#include <libproc.h>
#include <mach/mach_time.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/proc_info.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
static void *spin(void *a) { volatile long n = 0; for (;;) n++; return a; }
static void *nap(void *a) { for (;;) usleep(50); return a; }
static void *idle(void *a) { for (;;) pause(); return a; }
static void *io(void *a) {
  char path[] = "/tmp/probeXXXXXX", buf[65536];
  int fd = mkstemp(path);
  unlink(path);
  memset(buf, 1, sizeof buf);
  for (;;) { pwrite(fd, buf, sizeof buf, (off_t)(rand() % 512) * 65536); fcntl(fd, F_FULLFSYNC); }
  return a;
}
static double now(void) { struct timespec t; clock_gettime(CLOCK_MONOTONIC, &t); return t.tv_sec * 1e3 + t.tv_nsec / 1e6; }
static int moving(pid_t pid, char *text) {
  uint64_t ids[64];
  int n = proc_pidinfo(pid, PROC_PIDLISTTHREADS, 0, ids, sizeof ids) / 8, any = 0;
  char *p = text;
  for (int i = 0; i < n; i++) {
    struct proc_threadinfo t;
    if (proc_pidinfo(pid, PROC_PIDTHREADINFO, ids[i], &t, sizeof t) != sizeof t) continue;
    p += sprintf(p, "%d", t.pth_run_state);
    any |= t.pth_run_state == 1 || t.pth_run_state == 4;
  }
  *p = 0;
  return any;
}
int main(void) {
  struct { const char *name; void *(*f)(void *); int count; } kinds[] = {
      {"spin", spin, 1}, {"spin", spin, 8}, {"nap", nap, 8}, {"idle", idle, 8}, {"io", io, 1}, {"io", io, 6}};
  for (int k = 0; k < 6; k++)
    for (int s = 0; s < 2; s++) {
      pid_t pid = fork();
      if (!pid) {
        setpgid(0, 0);
        for (int i = 1; i < kinds[k].count; i++) { pthread_t t; pthread_create(&t, 0, kinds[k].f, 0); }
        kinds[k].f(0);
      }
      usleep(300000);
      double worst = 0; int stuck = 0; char text[256] = "", last[256] = "";
      for (int i = 0; i < 100 && stuck < 3; i++) {
        int st;
        kill(pid, s ? SIGSTOP : SIGTSTP);
        waitpid(pid, &st, WUNTRACED);
        double from = now();
        while (moving(pid, text) && now() - from < 3000) usleep(100);
        double took = now() - from;
        if (took >= 3000) { stuck++; strcpy(last, text); }
        if (took > worst) worst = took;
        kill(pid, SIGCONT);
        usleep(3000);
      }
      printf("PROBE %s x%d %s: worst %.2f ms, stuck %d %s, at rest %s\n", kinds[k].name, kinds[k].count, s ? "STOP" : "TSTP", worst, stuck, last, text);
      fflush(stdout);
      kill(pid, SIGKILL);
      waitpid(pid, 0, 0);
    }
}
