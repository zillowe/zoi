/*
 * syscheck: the C side of distro-check.sh.
 *
 * Checks what only the C library can answer: POSIX.1 and XSI versions,
 * the mandatory and optional POSIX options (sysconf), limits against the
 * minimums POSIX requires (sysconf, pathconf), the utility search path
 * (confstr), the POSIX and UTF-8 locales, the clocks, which functions the
 * library has (dlsym), and whether a few of them behave as POSIX says.
 *
 * Each result is printed as one line, "LEVEL<TAB>ID<TAB>MESSAGE", where
 * LEVEL is PASS, FAIL, WARN or INFO and ID stays the same between versions;
 * distro-check.sh reads and counts them. Build it with any C99 or newer
 * compiler (`just distro-check` uses clang), with -ldl where dlsym() is not
 * in the C library itself (glibc before 2.34):
 *
 *     cc -std=c17 -O2 -pthread -o syscheck syscheck.c -ldl
 *
 * For an unbooted root, distro-check.sh compiles it inside the root with the
 * root's own compiler, so the root's C library is the one that answers.
 */

/* RTLD_DEFAULT needs it in glibc and musl; it includes POSIX and XSI. */
#define _GNU_SOURCE

#include <ctype.h>
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <fnmatch.h>
#include <iconv.h>
#include <langinfo.h>
#include <limits.h>
#include <locale.h>
#include <pthread.h>
#include <regex.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

/* Prints one result line: LEVEL, the ID in lowercase without a leading "_"
 * and with "-" for the others, and the formatted message, separated by tabs. */
__attribute__((format(printf, 3, 4)))
static void result(const char *level, const char *id, const char *fmt, ...)
{
    va_list args;
    printf("%s\t", level);
    while (*id == '_') {
        id++;
    }
    for (; *id != '\0'; id++) {
        putchar(*id == '_' ? '-' : tolower((unsigned char)*id));
    }
    putchar('\t');
    va_start(args, fmt);
    vprintf(fmt, args);
    va_end(args);
    putchar('\n');
}

/* A sysconf() limit with the minimum POSIX requires. -1 means "no fixed
 * limit", which meets any minimum. */
struct limit {
    const char *name;
    int key;
    long minimum;
    /* Why falling short is expected, or NULL when it is a failure. */
    const char *known;
};

/* A sysconf() option: the year of the POSIX edition that made it mandatory,
 * or 0 when it is optional. */
struct option {
    const char *name;
    int key;
    int mandatory;
};

/* sysconf(), where -1 may mean "no limit" or "not known": *known tells. */
static long ask(int key, int *known)
{
    errno = 0;
    long value = sysconf(key);
    *known = value != -1 || errno == 0;
    return value;
}

static void check_limit(const struct limit *l)
{
    int known;
    long value = ask(l->key, &known);
    if (!known) {
        result("WARN", l->name, "%s: sysconf() does not know it", l->name);
    } else if (value == -1) {
        result("PASS", l->name, "%s: no fixed limit (minimum %ld)", l->name,
               l->minimum);
    } else if (value >= l->minimum) {
        result("PASS", l->name, "%s = %ld (POSIX minimum %ld)", l->name, value,
               l->minimum);
    } else if (l->known != NULL) {
        result("INFO", l->name, "%s = %ld, below the POSIX minimum %ld (%s)",
               l->name, value, l->minimum, l->known);
    } else {
        result("FAIL", l->name, "%s = %ld, below the POSIX minimum %ld", l->name,
               value, l->minimum);
    }
}

static void check_option(const struct option *o)
{
    int known;
    long value = ask(o->key, &known);
    if (value > 0) {
        result("PASS", o->name, "%s supported (%ld)", o->name, value);
    } else if (o->mandatory == 2008) {
        result("FAIL", o->name, "%s missing (mandatory since POSIX.1-2008)",
               o->name);
    } else if (o->mandatory != 0) {
        result("WARN", o->name, "%s missing (mandatory since POSIX.1-%d)",
               o->name, o->mandatory);
    } else {
        result("INFO", o->name, "%s not supported (optional)", o->name);
    }
}

static void check_path_limit(const char *name, int key, long minimum)
{
    errno = 0;
    long value = pathconf("/", key);
    if (value == -1 && errno != 0) {
        result("WARN", name, "%s on /: pathconf() does not know it", name);
    } else if (value == -1) {
        result("PASS", name, "%s on /: no fixed limit (minimum %ld)", name,
               minimum);
    } else if (value >= minimum) {
        result("PASS", name, "%s on / = %ld (POSIX minimum %ld)", name, value,
               minimum);
    } else {
        result("FAIL", name, "%s on / = %ld, below the POSIX minimum %ld", name,
               value, minimum);
    }
}

static void check_versions(void)
{
    long posix = sysconf(_SC_VERSION);
    if (posix >= 202405L) {
        result("PASS", "posix-version", "POSIX.1 version %ld (POSIX.1-2024)", posix);
    } else if (posix >= 200809L) {
        result("PASS", "posix-version", "POSIX.1 version %ld (POSIX.1-2008)", posix);
    } else {
        result("FAIL", "posix-version", "POSIX.1 version %ld, older than POSIX.1-2008", posix);
    }
    long posix2 = sysconf(_SC_2_VERSION);
    if (posix2 >= 200809L) {
        result("PASS", "posix2-version", "POSIX.2 (shell and utilities) version %ld", posix2);
    } else {
        result("WARN", "posix2-version", "POSIX.2 (shell and utilities) version %ld", posix2);
    }
#ifdef _SC_XOPEN_VERSION
    long xopen = sysconf(_SC_XOPEN_VERSION);
    if (xopen >= 700) {
        result("PASS", "xopen-version", "X/Open (SUS) version %ld", xopen);
    } else {
        result("WARN", "xopen-version", "X/Open (SUS) version %ld, older than SUSv4", xopen);
    }
#endif
}

static void check_path(void)
{
    char path[PATH_MAX];
    size_t n = confstr(_CS_PATH, path, sizeof path);
    if (n == 0 || n > sizeof path) {
        result("FAIL", "path", "confstr(_CS_PATH) gives no utility path");
        return;
    }
    result("PASS", "path", "Standard utility path: %s", path);
    char *save = NULL;
    for (char *dir = strtok_r(path, ":", &save); dir != NULL;
         dir = strtok_r(NULL, ":", &save)) {
        struct stat st;
        if (stat(dir, &st) != 0 || !S_ISDIR(st.st_mode)) {
            result("WARN", "path-directory", "%s from _CS_PATH does not exist", dir);
        }
    }
}

static void check_locales(void)
{
    if (setlocale(LC_ALL, "POSIX") != NULL) {
        result("PASS", "posix-locale", "The POSIX locale loads");
    } else {
        result("FAIL", "posix-locale", "The POSIX locale does not load");
    }
    const char *utf8[] = {"C.UTF-8", "C.utf8", "en_US.UTF-8"};
    for (size_t i = 0; i < sizeof utf8 / sizeof utf8[0]; i++) {
        if (setlocale(LC_ALL, utf8[i]) != NULL) {
            const char *codeset = nl_langinfo(CODESET);
            if (strcmp(codeset, "UTF-8") == 0) {
                result("PASS", "utf8-locale", "UTF-8 locale %s loads", utf8[i]);
                setlocale(LC_ALL, "C");
                return;
            }
        }
    }
    setlocale(LC_ALL, "C");
    result("WARN", "utf8-locale", "No UTF-8 locale loads (C.UTF-8, en_US.UTF-8)");
}

static void check_clocks(void)
{
    struct timespec res;
    if (clock_getres(CLOCK_REALTIME, &res) == 0) {
        result("PASS", "clock-realtime", "CLOCK_REALTIME resolution %ld ns",
               res.tv_sec * 1000000000L + res.tv_nsec);
    } else {
        result("FAIL", "clock-realtime", "CLOCK_REALTIME unavailable");
    }
#ifdef CLOCK_MONOTONIC
    if (clock_getres(CLOCK_MONOTONIC, &res) == 0) {
        result("PASS", "clock-monotonic", "CLOCK_MONOTONIC resolution %ld ns",
               res.tv_sec * 1000000000L + res.tv_nsec);
    } else {
        result("WARN", "clock-monotonic", "CLOCK_MONOTONIC unavailable");
    }
#endif
}

/* Looks for each function of NAMES in the C library, and reports the missing
 * ones in one line. */
static void look_for(const char *level, const char *id, const char *what,
                     const char *const *names)
{
    char missing[1024] = "";
    int total = 0;
    int found = 0;
    for (; *names != NULL; names++) {
        total++;
        if (dlsym(RTLD_DEFAULT, *names) != NULL) {
            found++;
        } else if (strlen(missing) + strlen(*names) + 2 < sizeof missing) {
            strcat(missing, " ");
            strcat(missing, *names);
        }
    }
    if (found == total) {
        result("PASS", id, "%s (%d/%d)", what, found, total);
    } else {
        result(level, id, "%s (%d/%d), missing:%s", what, found, total,
               missing);
    }
}

/* Functions are looked up by name in the running C library, so nothing here
 * depends on what its headers declare. Those that a library may define as
 * macros or in another library (stat, atexit, the mathematical ones) are
 * left out. */
static void check_functions(void)
{
    if (dlsym(RTLD_DEFAULT, "printf") == NULL) {
        result("INFO", "functions",
               "Functions are not checked: this helper is statically linked");
        return;
    }
    static const char *const base[] = {
        "aio_read", "aio_suspend", "clock_nanosleep", "confstr", "dprintf",
        "duplocale", "execve", "faccessat", "fdopendir", "fexecve", "fmemopen",
        "fnmatch", "fork", "freeaddrinfo", "getaddrinfo", "getdelim",
        "getline", "getnameinfo", "glob", "iconv_open", "if_nameindex",
        "linkat", "mkdtemp", "mkstemp", "mmap", "newlocale", "nftw",
        "nl_langinfo_l", "open_memstream", "openat", "poll",
        "posix_openpt", "pselect", "pthread_barrier_wait", "pthread_create",
        "pthread_mutex_consistent", "pthread_mutex_timedlock",
        "pthread_rwlock_rdlock", "pthread_spin_lock", "readlinkat",
        "regcomp", "renameat", "sem_open", "sem_timedwait", "sigaction",
        "sigqueue", "sigtimedwait", "strfmon", "strndup", "strsignal",
        "strtok_r", "timer_create", "tcgetsid", "uselocale", "utimensat",
        "wcsnrtombs", "wordexp", NULL,
    };
    static const char *const options[] = {
        "fdatasync", "mlockall", "mq_open", "msync", "posix_fadvise",
        "posix_fallocate", "posix_madvise", "posix_memalign", "posix_spawn",
        "pthread_getcpuclockid", "pthread_mutexattr_setprotocol",
        "sched_setscheduler", "shm_open", NULL,
    };
    static const char *const xsi[] = {
        "fmtmsg", "ftok", "getutxent", "hcreate", "insque", "lfind",
        "msgget", "nice", "putenv", "random", "semget", "shmget", "syslog",
        "tsearch", "waitid", "writev", NULL,
    };
    /* New in POSIX.1-2024, and in glibc and musl of the last years. */
    static const char *const issue8[] = {
        "_Fork", "accept4", "aligned_alloc", "asprintf", "bindtextdomain",
        "dladdr", "dup3", "getentropy", "getresgid", "getresuid", "gettext",
        "memmem", "mkostemp", "ngettext", "pipe2", "ppoll", "ptsname_r",
        "qsort_r", "quick_exit", "reallocarray", "secure_getenv",
        "setresgid", "setresuid", "strlcat", "strlcpy", "thrd_create",
        "timespec_get", "vasprintf", NULL,
    };
    /* New too, but glibc 2.44 or musl 1.2 lacks them. */
    static const char *const issue8_rare[] = {
        "getlocalename_l", "posix_close", "posix_devctl", "posix_getdents",
        "posix_spawn_file_actions_addchdir",
        "posix_spawn_file_actions_addfchdir", "pthread_cond_clockwait",
        "pthread_mutex_clocklock", "pthread_rwlock_clockrdlock",
        "sem_clockwait", "sig2str", "str2sig", "tcgetwinsize",
        "tcsetwinsize", "wcslcat", "wcslcpy", NULL,
    };
    look_for("FAIL", "functions", "Functions every POSIX.1-2008 system has",
             base);
    look_for("WARN", "functions-options",
             "Functions of the options Linux programs use", options);
    look_for("WARN", "functions-xsi", "Functions of the XSI option", xsi);
    look_for("WARN", "functions-new", "Functions new in POSIX.1-2024",
             issue8);
    look_for("INFO", "functions-new-rare",
             "Functions new in POSIX.1-2024 that not every C library has yet",
             issue8_rare);
}

/* Reports whether the behaviour WHAT is as POSIX requires. */
static void behaves(int ok, const char *id, const char *what)
{
    if (ok) {
        result("PASS", id, "%s", what);
    } else {
        result("FAIL", id, "%s: not as POSIX requires", what);
    }
}

static void *add_one(void *value)
{
    ++*(int *)value;
    return value;
}

static volatile sig_atomic_t caught;

static void on_signal(int sig, siginfo_t *info, void *context)
{
    (void)context;
    caught = sig == SIGRTMIN ? info->si_value.sival_int : -1;
}

/* A few calls whose results every program relies on. */
static void check_behaviour(void)
{
    char text[64];
    volatile size_t room_for_3 = 4; /* The compiler would warn. */
    int n = snprintf(text, room_for_3, "%s", "abcdef");
    behaves(n == 6 && strcmp(text, "abc") == 0, "c-snprintf",
            "snprintf() cuts the text and returns its full length");

    regex_t re;
    regmatch_t match[2];
    int ok = regcomp(&re, "^a(b+)c$", REG_EXTENDED) == 0;
    if (ok) {
        ok = regexec(&re, "abbc", 2, match, 0) == 0 && match[1].rm_so == 1 &&
             match[1].rm_eo == 3 && regexec(&re, "ac", 0, NULL, 0) != 0;
        regfree(&re);
    }
    behaves(ok, "c-regex", "regcomp() and regexec() match a group");

    behaves(fnmatch("*.[ch]", "a.c", 0) == 0 &&
                fnmatch("*", ".a", FNM_PERIOD) == FNM_NOMATCH,
            "c-fnmatch", "fnmatch() matches a file name");

    setenv("TZ", "EST5EDT,M3.2.0,M11.1.0", 1);
    tzset();
    time_t summer = 1720000000; /* 2024-07-03 09:46:40 UTC */
    struct tm tm;
    ok = localtime_r(&summer, &tm) != NULL && tm.tm_hour == 5 &&
         tm.tm_isdst > 0 && mktime(&tm) == summer;
    unsetenv("TZ");
    tzset();
    behaves(ok, "c-timezone",
            "localtime_r() and mktime() follow a POSIX TZ with daylight "
            "saving time");

    iconv_t cd = iconv_open("UTF-8", "ISO-8859-1");
    ok = cd != (iconv_t)-1;
    if (ok) {
        char in[] = "\xe9";
        char *from = in;
        char *to = text;
        size_t left = 1;
        size_t room = sizeof text;
        ok = iconv(cd, &from, &left, &to, &room) != (size_t)-1 &&
             memcmp(text, "\xc3\xa9", 2) == 0;
        iconv_close(cd);
    }
    behaves(ok, "c-iconv", "iconv() converts ISO-8859-1 to UTF-8");

    pthread_t thread;
    int number = 1;
    ok = pthread_create(&thread, NULL, add_one, &number) == 0 &&
         pthread_join(thread, NULL) == 0 && number == 2;
    behaves(ok, "c-threads", "pthread_create() and pthread_join()");

    int *shared = mmap(NULL, sizeof *shared, PROT_READ | PROT_WRITE,
                       MAP_SHARED | MAP_ANONYMOUS, -1, 0);
    ok = shared != MAP_FAILED;
    if (ok) {
        fflush(stdout);
        pid_t child = fork();
        if (child == 0) {
            *shared = 7;
            _exit(3);
        }
        int status = 0;
        ok = child > 0 && waitpid(child, &status, 0) == child &&
             WIFEXITED(status) && WEXITSTATUS(status) == 3 && *shared == 7;
        munmap(shared, sizeof *shared);
    }
    behaves(ok, "c-fork",
            "fork(), waitpid() and memory shared with the child");

    struct sigaction action;
    memset(&action, 0, sizeof action);
    action.sa_sigaction = on_signal;
    action.sa_flags = SA_SIGINFO;
    sigemptyset(&action.sa_mask);
    union sigval value;
    value.sival_int = 42;
    ok = sigaction(SIGRTMIN, &action, NULL) == 0 &&
         sigqueue(getpid(), SIGRTMIN, value) == 0 && caught == 42;
    behaves(ok, "c-signals", "sigqueue() delivers a realtime signal's value");

    int ends[2];
    ok = pipe(ends) == 0;
    if (ok) {
        ok = fcntl(ends[0], F_SETFD, FD_CLOEXEC) == 0 &&
             fcntl(ends[0], F_GETFD) == FD_CLOEXEC &&
             write(ends[1], "x", 1) == 1 && read(ends[0], text, 2) == 1;
        close(ends[0]);
        close(ends[1]);
    }
    behaves(ok, "c-pipe", "pipe() and the close-on-exec flag");

    char *real = realpath("/./", NULL);
    behaves(real != NULL && strcmp(real, "/") == 0, "c-realpath",
            "realpath() allocates its result");
    free(real);

    errno = 0;
    behaves(strtol("99999999999999999999", NULL, 10) == LONG_MAX &&
                errno == ERANGE && strtol("0x1f", NULL, 0) == 31,
            "c-strtol", "strtol() finds the base and reports overflow");
}

int main(void)
{
    struct utsname u;
    if (uname(&u) == 0) {
        result("INFO", "kernel", "Kernel: %s %s %s", u.sysname, u.release, u.machine);
    }

    check_versions();

    static const struct option options[] = {
        /* Mandatory in POSIX.1-2008 and later. */
        {"_POSIX_ASYNCHRONOUS_IO", _SC_ASYNCHRONOUS_IO, 2008},
        {"_POSIX_BARRIERS", _SC_BARRIERS, 2008},
        {"_POSIX_CLOCK_SELECTION", _SC_CLOCK_SELECTION, 2008},
        {"_POSIX_JOB_CONTROL", _SC_JOB_CONTROL, 2008},
        {"_POSIX_MAPPED_FILES", _SC_MAPPED_FILES, 2008},
        {"_POSIX_MEMORY_PROTECTION", _SC_MEMORY_PROTECTION, 2008},
        {"_POSIX_READER_WRITER_LOCKS", _SC_READER_WRITER_LOCKS, 2008},
        {"_POSIX_REALTIME_SIGNALS", _SC_REALTIME_SIGNALS, 2008},
        {"_POSIX_REGEXP", _SC_REGEXP, 2008},
        {"_POSIX_SAVED_IDS", _SC_SAVED_IDS, 2008},
        {"_POSIX_SEMAPHORES", _SC_SEMAPHORES, 2008},
        {"_POSIX_SHELL", _SC_SHELL, 2008},
        {"_POSIX_SPIN_LOCKS", _SC_SPIN_LOCKS, 2008},
        {"_POSIX_THREAD_SAFE_FUNCTIONS", _SC_THREAD_SAFE_FUNCTIONS, 2008},
        {"_POSIX_THREADS", _SC_THREADS, 2008},
        {"_POSIX_TIMEOUTS", _SC_TIMEOUTS, 2008},
        {"_POSIX_TIMERS", _SC_TIMERS, 2008},
        /* Mandatory since POSIX.1-2024. */
        {"_POSIX_MONOTONIC_CLOCK", _SC_MONOTONIC_CLOCK, 2024},
        /* Optional. */
        {"_POSIX_ADVISORY_INFO", _SC_ADVISORY_INFO, 0},
        {"_POSIX_CPUTIME", _SC_CPUTIME, 0},
        {"_POSIX_FSYNC", _SC_FSYNC, 0},
        {"_POSIX_IPV6", _SC_IPV6, 0},
#ifdef _SC_DEVICE_CONTROL
        {"_POSIX_DEVICE_CONTROL", _SC_DEVICE_CONTROL, 0},
#endif
        {"_POSIX_MEMLOCK", _SC_MEMLOCK, 0},
        {"_POSIX_MEMLOCK_RANGE", _SC_MEMLOCK_RANGE, 0},
        {"_POSIX_MESSAGE_PASSING", _SC_MESSAGE_PASSING, 0},
        {"_POSIX_PRIORITIZED_IO", _SC_PRIORITIZED_IO, 0},
        {"_POSIX_PRIORITY_SCHEDULING", _SC_PRIORITY_SCHEDULING, 0},
        {"_POSIX_RAW_SOCKETS", _SC_RAW_SOCKETS, 0},
        {"_POSIX_SHARED_MEMORY_OBJECTS", _SC_SHARED_MEMORY_OBJECTS, 0},
        {"_POSIX_SPAWN", _SC_SPAWN, 0},
        {"_POSIX_SYNCHRONIZED_IO", _SC_SYNCHRONIZED_IO, 0},
        {"_POSIX_THREAD_ATTR_STACKADDR", _SC_THREAD_ATTR_STACKADDR, 0},
        {"_POSIX_THREAD_ATTR_STACKSIZE", _SC_THREAD_ATTR_STACKSIZE, 0},
        {"_POSIX_THREAD_CPUTIME", _SC_THREAD_CPUTIME, 0},
        {"_POSIX_THREAD_PRIO_INHERIT", _SC_THREAD_PRIO_INHERIT, 0},
        {"_POSIX_THREAD_PRIO_PROTECT", _SC_THREAD_PRIO_PROTECT, 0},
        {"_POSIX_THREAD_PROCESS_SHARED", _SC_THREAD_PROCESS_SHARED, 0},
        {"_POSIX_THREAD_PRIORITY_SCHEDULING",
         _SC_THREAD_PRIORITY_SCHEDULING, 0},
        {"_POSIX2_C_DEV", _SC_2_C_DEV, 0},
        {"_POSIX2_LOCALEDEF", _SC_2_LOCALEDEF, 0},
        {"_POSIX2_SW_DEV", _SC_2_SW_DEV, 0},
        {"_POSIX2_UPE", _SC_2_UPE, 0},
        {"_XOPEN_CRYPT", _SC_XOPEN_CRYPT, 0},
        {"_XOPEN_ENH_I18N", _SC_XOPEN_ENH_I18N, 0},
        {"_XOPEN_REALTIME", _SC_XOPEN_REALTIME, 0},
        {"_XOPEN_SHM", _SC_XOPEN_SHM, 0},
        {"_XOPEN_UNIX", _SC_XOPEN_UNIX, 0},
    };
    for (size_t i = 0; i < sizeof options / sizeof options[0]; i++) {
        check_option(&options[i]);
    }

    /* The minimums of <limits.h> (_POSIX_* and _POSIX2_* values). */
    static const struct limit limits[] = {
        {"AIO_LISTIO_MAX", _SC_AIO_LISTIO_MAX, 2, NULL},
        {"AIO_MAX", _SC_AIO_MAX, 1, NULL},
        {"ARG_MAX", _SC_ARG_MAX, 4096, NULL},
        {"ATEXIT_MAX", _SC_ATEXIT_MAX, 32, NULL},
        {"BC_BASE_MAX", _SC_BC_BASE_MAX, 99, NULL},
        {"BC_DIM_MAX", _SC_BC_DIM_MAX, 2048, NULL},
        {"BC_SCALE_MAX", _SC_BC_SCALE_MAX, 99, NULL},
        {"BC_STRING_MAX", _SC_BC_STRING_MAX, 1000, NULL},
        {"CHILD_MAX", _SC_CHILD_MAX, 25, NULL},
        {"COLL_WEIGHTS_MAX", _SC_COLL_WEIGHTS_MAX, 2, NULL},
        {"DELAYTIMER_MAX", _SC_DELAYTIMER_MAX, 32, NULL},
        {"EXPR_NEST_MAX", _SC_EXPR_NEST_MAX, 32, NULL},
        {"HOST_NAME_MAX", _SC_HOST_NAME_MAX, 255,
         "Linux limits host names to 64 bytes on every system"},
        {"IOV_MAX", _SC_IOV_MAX, 16, NULL},
        {"LINE_MAX", _SC_LINE_MAX, 2048, NULL},
        {"LOGIN_NAME_MAX", _SC_LOGIN_NAME_MAX, 9, NULL},
        {"MQ_OPEN_MAX", _SC_MQ_OPEN_MAX, 8, NULL},
        {"MQ_PRIO_MAX", _SC_MQ_PRIO_MAX, 32, NULL},
        {"NGROUPS_MAX", _SC_NGROUPS_MAX, 8, NULL},
        {"OPEN_MAX", _SC_OPEN_MAX, 20, NULL},
        {"PAGESIZE", _SC_PAGESIZE, 1, NULL},
        {"RE_DUP_MAX", _SC_RE_DUP_MAX, 255, NULL},
        {"RTSIG_MAX", _SC_RTSIG_MAX, 8, NULL},
        {"SEM_NSEMS_MAX", _SC_SEM_NSEMS_MAX, 256, NULL},
        {"SEM_VALUE_MAX", _SC_SEM_VALUE_MAX, 32767, NULL},
        {"SIGQUEUE_MAX", _SC_SIGQUEUE_MAX, 32, NULL},
        {"STREAM_MAX", _SC_STREAM_MAX, 8, NULL},
        {"SYMLOOP_MAX", _SC_SYMLOOP_MAX, 8, NULL},
        {"THREAD_DESTRUCTOR_ITERATIONS", _SC_THREAD_DESTRUCTOR_ITERATIONS, 4,
         NULL},
        {"THREAD_KEYS_MAX", _SC_THREAD_KEYS_MAX, 128, NULL},
        {"THREAD_THREADS_MAX", _SC_THREAD_THREADS_MAX, 64, NULL},
        {"TIMER_MAX", _SC_TIMER_MAX, 32, NULL},
        {"TTY_NAME_MAX", _SC_TTY_NAME_MAX, 9, NULL},
        {"TZNAME_MAX", _SC_TZNAME_MAX, 6, NULL},
    };
    for (size_t i = 0; i < sizeof limits / sizeof limits[0]; i++) {
        check_limit(&limits[i]);
    }

    check_path_limit("LINK_MAX", _PC_LINK_MAX, 8);
    /* The XSI minimums, as every Linux C library has the XSI option. */
    check_path_limit("NAME_MAX", _PC_NAME_MAX, 255);
    check_path_limit("PATH_MAX", _PC_PATH_MAX, 1024);
    check_path_limit("PIPE_BUF", _PC_PIPE_BUF, 512);

    check_path();
    check_locales();
    check_clocks();
    check_functions();
    check_behaviour();
    return 0;
}
