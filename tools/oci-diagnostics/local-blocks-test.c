// Standalone x86 / Wine check for local-blocks.h. No SQL or logs on disk.
#define _WIN32_WINNT 0x0A00
#include "block-map-test.h"
#include <assert.h>

static char sample[BLOCK_BYTES];
static DWORD WINAPI write_group(void *arg) {
    uint32_t base=(uint32_t)(uintptr_t)arg;
    for (uint32_t i=1;i<=50;i++) capture_block(base+i,sample,sizeof(sample));
    return 0;
}

// Hold the parent's section open for the entire second run. Reusing a
// fixed name would now fail deterministically, regardless of scheduling.
static void run_child(void) {
    WCHAR exe[MAX_PATH],command[]=L"local-blocks-test.exe child";
    DWORD n=GetModuleFileNameW(NULL,exe,ARRAYSIZE(exe));
    assert(n && n<ARRAYSIZE(exe));
    STARTUPINFOW startup={0};
    startup.cb=sizeof(startup);
    PROCESS_INFORMATION child;
    assert(CreateProcessW(exe,command,NULL,NULL,FALSE,0,NULL,NULL,&startup,&child));
    CloseHandle(child.hThread);
    assert(WaitForSingleObject(child.hProcess,20000)==WAIT_OBJECT_0);
    DWORD code;
    assert(GetExitCodeProcess(child.hProcess,&code) && code==0);
    CloseHandle(child.hProcess);
}

int main(int argc,char **argv) {
    assert(argc==1 || (argc==2 && !strcmp(argv[1],"child")));
    const WCHAR *key=L"ALTORA_OCI_BLOCK_MAP";
    WCHAR name[TEST_MAP_CHARS],duplicate[TEST_MAP_CHARS];
    HANDLE section=create_test_map(name);
    assert(section);
    assert(!create_test_map(duplicate) && GetLastError()==ERROR_ALREADY_EXISTS);
    LocalBlocks *map=MapViewOfFile(section,FILE_MAP_ALL_ACCESS,0,0,sizeof(*map));
    assert(map);
    map->magic=BLOCK_MAGIC;
    map->pid=GetCurrentProcessId();
    memset(sample,'X',sizeof(sample));
    sample[0]='A';
    sample[sizeof(sample)-1]='B';
    if (argc==2) {
        // The inherited name belongs to the parent, so the PID must reject this write.
        capture_block(1,sample,1);
    }
    SetEnvironmentVariableW(key,NULL);
    capture_block(1,sample,1);
    assert(!map->count);
    assert(SetEnvironmentVariableW(key,name));
    if (argc==1) {
        run_child();
        assert(!map->count && !map->overflow && !map->slots[0].stmt);
    }
    map->pid++;
    capture_block(1,sample,1);
    map->pid--;
    map->magic=0;
    capture_block(1,sample,1);
    map->magic=BLOCK_MAGIC;
    capture_block(0,sample,1);
    capture_block(1,sample,0);
    capture_block(1,sample,BLOCK_BYTES+1);
    assert(!map->count && !map->overflow && !map->slots[0].stmt);

    HANDLE threads[5];
    for (int i=0;i<5;i++) {
        threads[i]=CreateThread(NULL,0,write_group,(void *)(uintptr_t)(50*i),0,NULL);
        assert(threads[i]);
    }
    assert(WaitForMultipleObjects(5,threads,TRUE,30000)==WAIT_OBJECT_0);
    for (int i=0;i<5;i++) CloseHandle(threads[i]);
    assert(map->count==BLOCK_LIMIT && !map->overflow);
    capture_block(251,sample,1);
    assert(map->count==BLOCK_LIMIT && map->overflow);
    int seen[BLOCK_LIMIT+1]={0};
    for (int i=0;i<BLOCK_LIMIT;i++) {
        LocalBlock *slot=&map->slots[i];
        assert(slot->stmt>0 && slot->stmt<=BLOCK_LIMIT && !seen[slot->stmt]++);
        assert(slot->length==sizeof(sample) && !memcmp(slot->text,sample,sizeof(sample)));
    }
    SecureZeroMemory(map,sizeof(*map));
    UnmapViewOfFile(map);
    CloseHandle(section);
    assert(!OpenFileMappingW(FILE_MAP_READ,FALSE,name));
    return 0;
}
