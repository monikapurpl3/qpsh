#ifndef HOST_SYS_STAT_H
#define HOST_SYS_STAT_H
#include_next <sys/stat.h>
#include <direct.h>

typedef unsigned short mode_t;
#define S_ISREG(m) (((m) & _S_IFMT) == _S_IFREG)
#define S_ISDIR(m) (((m) & _S_IFMT) == _S_IFDIR)
#define S_ISLNK(m) 0
/* As Linux has them: for what the tools write into archives. */
#define S_IFBLK 0060000
#define S_IFIFO 0010000
#define S_IFLNK 0120000
#define S_IFSOCK 0140000
#define S_IRUSR _S_IREAD
#define S_IWUSR _S_IWRITE
#define S_IXUSR _S_IEXEC
/* (A folder has the rights of the one that it is in.) */
#define mkdir(path, mode) _mkdir(path)
#endif
