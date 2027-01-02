#ifndef ALTORA_PACKAGE_API_INTERNAL_H
#define ALTORA_PACKAGE_API_INTERNAL_H

#include "dictionary-wire.h"
#include "block-wire.h"
#include <stddef.h>

struct PackageEnvironment {
    uint16_t port;
    int timeout_ms;
    PackageProfile profile;
    PackageSession *sessions;
    PackageCommand *commands; // created without an explicit owner
};

// Private interface between the transport adapter and the command layer.
// On success the session exclusively owns this established channel, and
// will call dispose(context) exactly once, even after a failed exchange.
PackageStatus package_session_adopt(PackageSession **out,const PackageWire *wire,
                                    PackageProfile profile,void (*dispose)(void *));
PackageStatus package_environment_adopt(PackageEnvironment *environment,PackageSession **out,
                                        const PackageWire *wire,void (*dispose)(void *));
static inline int package_profile_valid(PackageProfile profile) {
    return profile==PACKAGE_CP1251 || profile==PACKAGE_UTF16LE;
}

// The handler borrows the exact UTF-8 span only until it returns. It is
// never called for an invalid command or invalid application text.
typedef PackageStatus (*PackageSqlHandler)(PackageCommand *,const char *,uint32_t);
PackageStatus package_command_sql(PackageCommand *command,const void *text,size_t bytes,
                                  PackageSqlHandler handler);

// With a projection, check a SELECT. Otherwise describe a block.
// Copy only the checked description. Even a failed R closes the channel.
typedef union {
    BlockDescription block;
    DictionaryDescription select;
} PackageDescription;
PackageStatus package_temporary_description(const PackageEnvironment *environment,
                                            const char *sql,uint32_t bytes,
                                            const DictionaryDescription *projection,
                                            PackageDescription *out,PackageResult *result);

// Accept only a validated UTF-8 span as provided by package_command_sql.
int package_dictionary_select(const char *sql,uint32_t bytes,DictionaryDescription *out);

#endif
