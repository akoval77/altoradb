#ifndef ALTORA_PACKAGE_API_H
#define ALTORA_PACKAGE_API_H

#include <stdint.h>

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

// Closes the channel, clears the handle and invalidates all commands.
// Their handles remain safe to free, even if a new session is opened.
void package_session_close(PackageSession **session);

#endif
