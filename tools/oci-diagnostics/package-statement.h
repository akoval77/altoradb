#ifndef ALTORA_PACKAGE_STATEMENT_H
#define ALTORA_PACKAGE_STATEMENT_H

#include "package-wire.h"

typedef struct PackageStatement PackageStatement;

// Both operations are local. Preparation owns a copy and returns NULL on
// invalid input, an unrecognized header or allocation failure.
PackageStatement *package_prepare(const char *sql,uint32_t size);
uint8_t package_describe(const PackageStatement *statement);
// Header already validated by sql_package_part_v12. CREATE=5, ALTER=7.
uint16_t package_ddl_type(const PackageStatement *statement);

// Pass the current channel and its nonzero session ID from H. First execute
// binds the statement. Keep its transport context alive until release.
// The wrapper may be temporary. Serialize calls per statement and per session.
PackageStatus package_execute(PackageStatement *statement,const PackageWire *wire,
                              uint64_t session,PackageResult *result);
void package_release(PackageStatement *statement);

#endif
