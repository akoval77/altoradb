#ifndef ALTORA_LOCAL_BLOCKS_H
#define ALTORA_LOCAL_BLOCKS_H

#include <windows.h>
#include <stdint.h>
#include <string.h>

// Pagefile-backed section created and owned by local-blocks.ps1. Its header
// and each fixed-size slot are little-endian. Only count publishes a slot.
enum { BLOCK_LIMIT=250, BLOCK_BYTES=65536, BLOCK_MAGIC=0x414C5431 };
typedef struct {
    uint32_t stmt,length;
    char text[BLOCK_BYTES];
} LocalBlock;
typedef struct {
    uint32_t magic,pid;
    LONG count,overflow;
    LocalBlock slots[BLOCK_LIMIT];
} LocalBlocks;
_Static_assert(sizeof(LocalBlocks)==16+BLOCK_LIMIT*(8+BLOCK_BYTES),"block map layout");

// Caller provides only validated UTF-8 PL/SQL rejected with AR_SYNTAX.
// An unavailable viewer must never affect the OCI result.
static inline void capture_block(uint32_t stmt,const char *text,size_t length) {
    static SRWLOCK writer=SRWLOCK_INIT;
    static const WCHAR prefix[]=L"Local\\AltoraBlock";
    WCHAR name[ARRAYSIZE(prefix)+32];
    DWORD n=GetEnvironmentVariableW(L"ALTORA_OCI_BLOCK_MAP",name,ARRAYSIZE(name));
    if (n!=ARRAYSIZE(name)-1 || memcmp(name,prefix,sizeof(prefix)-sizeof(WCHAR)) ||
        wcsspn(name+ARRAYSIZE(prefix)-1,L"0123456789abcdef")!=32 ||
        !stmt || !text || !length || length>BLOCK_BYTES) return;

    HANDLE section=OpenFileMappingW(FILE_MAP_WRITE,FALSE,name);
    if (!section) return;
    LocalBlocks *map=MapViewOfFile(section,FILE_MAP_WRITE,0,0,sizeof(LocalBlocks));
    if (map) {
        AcquireSRWLockExclusive(&writer);
        if (map->magic==BLOCK_MAGIC && map->pid==GetCurrentProcessId()) {
            LONG i=map->count;
            if (i>=0 && i<BLOCK_LIMIT) {
                LocalBlock *slot=&map->slots[i];
                slot->stmt=stmt;
                slot->length=(uint32_t)length;
                memcpy(slot->text,text,length);
                InterlockedExchange(&map->count,i+1);
            } else if (i==BLOCK_LIMIT) {
                map->overflow=1;
            }
        }
        ReleaseSRWLockExclusive(&writer);
        UnmapViewOfFile(map);
    }
    CloseHandle(section);
}
#endif
