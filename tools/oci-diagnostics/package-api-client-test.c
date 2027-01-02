// Compiled in isolation with just the public header and static archive.
#include "package-api.h"
#include <assert.h>
#include <stdlib.h>
#include <string.h>

int main(int argc,char **argv) {
    assert(argc==3);
    uint16_t port=(uint16_t)atoi(argv[1]);
    PackageProfile profile=!strcmp(argv[2],"cp1251") ? PACKAGE_CP1251 : PACKAGE_UTF16LE;
    PackageSession *session=NULL;
    PackageCommand *first=NULL,*second=NULL,*third=NULL;
    assert(package_session_open(&session,port,5000,0)==PACKAGE_INPUT);
    assert(package_session_open(&session,port,5000,profile)==PACKAGE_OK && session);
    assert(package_session_open(&session,port,5000,profile)==PACKAGE_INPUT);
    assert(package_command_create(session,&first)==PACKAGE_OK);
    assert(package_command_create(session,&second)==PACKAGE_OK);
    assert(package_command_create(session,&third)==PACKAGE_OK);
    assert(package_command_free(&second)==PACKAGE_OK && !second);
    package_session_close(&session);
    assert(!session);
    assert(package_command_create(session,&second)==PACKAGE_INPUT && !second);
    assert(package_command_free(&first)==PACKAGE_OK && !first);
    assert(package_command_free(&third)==PACKAGE_OK && !third);
    return 0;
}
