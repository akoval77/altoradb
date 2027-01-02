#ifndef ALTORA_PACKAGE_API_H
#define ALTORA_PACKAGE_API_H

#include <stdint.h>
#include <stddef.h>

typedef enum {
    PACKAGE_OK,
    PACKAGE_INPUT,
    PACKAGE_BAD_VERSION,
    PACKAGE_REJECTED,
    PACKAGE_TRANSPORT,
    PACKAGE_PROTOCOL,
    PACKAGE_OUTPUT // local conversion failed after successful E or F
} PackageStatus;

typedef enum { PACKAGE_CP1251=171, PACKAGE_UTF16LE=1000 } PackageProfile;

typedef enum { PACKAGE_NONE, PACKAGE_DDL, PACKAGE_BLOCK, PACKAGE_SELECT } PackageKind;
enum { PACKAGE_SPECIFICATION=1, PACKAGE_BODY=2 };

typedef struct PackageSession PackageSession;
typedef struct PackageCommand PackageCommand;

// Initialize output handles to NULL. Serialize all operations on a session,
// including creation, use and release of its commands. One v12 connection
// to 127.0.0.1, one H and one text profile for the lifetime of the session.
// The timeout covers connect plus H, then each exchange separately.
PackageStatus package_session_open(PackageSession **session,uint16_t port,int timeout_ms,
                                   PackageProfile profile);

// A command belongs only to the specified session. Neither operation
// opens a connection. Free clears the handle on success.
PackageStatus package_command_create(PackageSession *session,PackageCommand **command);
PackageStatus package_command_free(PackageCommand **command);

// Application SQL in the session profile. Supply bytes without a terminator.
// A new prepare first releases any previous plan. A refused R on a live
// plan preserves it and stops preparation. DDL is local, SELECT and blocks
// send one P. No command is executed by Prepare.
PackageStatus package_command_prepare(PackageCommand *command,const void *text,size_t bytes);
PackageKind package_command_kind(const PackageCommand *command);
// PACKAGE_SPECIFICATION or PACKAGE_BODY for DDL, zero otherwise.
uint8_t package_command_part(const PackageCommand *command);

// Closes the channel, clears the handle and invalidates all commands.
// Their handles remain safe to free, even if a new session is opened.
void package_session_close(PackageSession **session);

#endif
