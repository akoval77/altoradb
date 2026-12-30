#ifndef ALTORA_BLOCK_MAP_TEST_H
#define ALTORA_BLOCK_MAP_TEST_H

#include "local-blocks.h"
#include <wchar.h>

// Concurrent Wine runs share the Local namespace. The PID is unique while
// the test is alive. Keep the viewer's exact 32-digit lowercase hex suffix.
enum { TEST_MAP_CHARS=ARRAYSIZE(L"Local\\AltoraBlock")+32 };
static inline HANDLE create_test_map(WCHAR name[TEST_MAP_CHARS]) {
    if (swprintf(name,TEST_MAP_CHARS,L"Local\\AltoraBlock%032lx",GetCurrentProcessId())
        !=TEST_MAP_CHARS-1) return NULL;
    HANDLE section=CreateFileMappingW(INVALID_HANDLE_VALUE,NULL,PAGE_READWRITE,
                                      0,sizeof(LocalBlocks),name);
    if (section && GetLastError()==ERROR_ALREADY_EXISTS) {
        CloseHandle(section);
        SetLastError(ERROR_ALREADY_EXISTS);
        return NULL;
    }
    return section;
}
#endif
