// Local synthetic driver. One decimal UTF-8 length line, then exactly those
// bytes. Flush every result so a second client can observe each publication.
#include "package-loopback.h"
#include "package-statement.h"
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>

static int decimal(const char *s,int limit) {
    int value=0;
    while (*s) {
        if (*s<'0' || *s>'9') return 0;
        int digit=*s++-'0';
        if (value>(limit-digit)/10) return 0;
        value=value*10+digit;
    }
    return value;
}

static const char *failure(PackageStatus status) {
    switch (status) {
    case PACKAGE_BAD_VERSION: return "BAD_VERSION";
    case PACKAGE_PROTOCOL: return "PROTOCOL";
    case PACKAGE_TRANSPORT: return "TRANSPORT";
    default: return "INPUT";
    }
}

static int report(PackageLoopback *c,PackageStatus status) {
    if (status==PACKAGE_REJECTED) printf("REJECTED %s\n",c->error);
    else puts(failure(status));
    return fflush(stdout)==0 && status==PACKAGE_REJECTED;
}

static int commands(PackageLoopback *c) {
    static char sql[65536];
    char line[7];
    while (fgets(line,sizeof(line),stdin)) {
        int i=0;
        while (line[i] && line[i]!='\n') i++;
        if (line[i]!='\n') return EXIT_FAILURE;
        line[i]=0;
        int size=decimal(line,sizeof(sql));
        if (!size || fread(sql,1,(size_t)size,stdin)!=(size_t)size) return EXIT_FAILURE;
        PackageStatement *statement=package_prepare(sql,(uint32_t)size);
        PackageResult result;
        PackageStatus status=package_execute(statement,&c->wire,c->session,&result);
        package_release(statement);
        printf("G %d ",size);
        if (status!=PACKAGE_OK) {
            if (!report(c,status)) return EXIT_FAILURE;
            continue;
        }
        printf("%s ",result.part==PACKAGE_BODY ? "BODY" : "SPECIFICATION");
        if (result.invalid) printf("INVALID %s %u %u\n",result.code,result.line,result.column);
        else puts("VALID");
        if (fflush(stdout)) return EXIT_FAILURE;
    }
    return ferror(stdin) ? EXIT_FAILURE : EXIT_SUCCESS;
}

int main(int argc,char **argv) {
    if (argc<2 || argc>3) return EXIT_FAILURE;
    int port=decimal(argv[1],65535);
    int timeout=argc==3 ? decimal(argv[2],INT_MAX) : 5000;
    PackageLoopback channel;
    PackageStatus status=package_connect(&channel,(uint16_t)port,timeout);
    if (status!=PACKAGE_OK) {
        printf("H ");
        report(&channel,status);
        return EXIT_FAILURE;
    }
    puts("H OK");
    int rc=fflush(stdout) ? EXIT_FAILURE : commands(&channel);
    package_disconnect(&channel);
    return rc;
}
