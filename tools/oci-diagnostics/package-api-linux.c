#include "package-api-internal.h"
#include "package-loopback.h"
#include <stdlib.h>

static void dispose_channel(void *context) {
    package_disconnect(context);
    free(context);
}

static PackageStatus open_channel(PackageEnvironment *environment,PackageSession **out,
                                  uint16_t port,int timeout_ms,PackageProfile profile) {
    if (!out || *out || !package_profile_valid(profile)) return PACKAGE_INPUT;
    PackageLoopback *channel=malloc(sizeof(*channel));
    if (!channel) return PACKAGE_INPUT;
    PackageStatus status=package_connect(channel,port,timeout_ms);
    if (status==PACKAGE_OK) {
        if (environment)
            status=package_environment_adopt(environment,out,&channel->wire,dispose_channel);
        else
            status=package_session_adopt(out,&channel->wire,profile,dispose_channel);
    }
    if (status!=PACKAGE_OK) dispose_channel(channel);
    return status;
}

PackageStatus package_session_open(PackageSession **out,uint16_t port,int timeout_ms,
                                   PackageProfile profile) {
    return open_channel(NULL,out,port,timeout_ms,profile);
}

PackageStatus package_environment_open(PackageEnvironment *environment,PackageSession **out) {
    if (!environment) return PACKAGE_INPUT;
    return open_channel(environment,out,environment->port,environment->timeout_ms,environment->profile);
}

PackageStatus package_temporary_description(const PackageEnvironment *environment,
                                            const char *sql,uint32_t bytes,
                                            const DictionaryDescription *projection,
                                            PackageDescription *out,PackageResult *result) {
    // Never adopt this channel into the environment. Keep both possible
    // plans in scope until disconnect, including on a refused R.
    PackageLoopback channel;
    BlockPlan block={0};
    DictionaryPlan select={0};
    PackageStatus status=package_connect(&channel,environment->port,environment->timeout_ms);
    if (status==PACKAGE_OK) {
        if (projection) {
            status=dictionary_prepare(&select,&channel.wire,sql,bytes,projection);
            if (status==PACKAGE_OK) {
                out->select=select.description;
                status=dictionary_release(&select);
            }
        } else {
            status=block_prepare(&block,&channel.wire,channel.session,sql,bytes);
            if (status==PACKAGE_OK) {
                out->block=block.description;
                status=block_release(&block,&channel.wire,channel.session);
            }
        }
    }
    if (status==PACKAGE_REJECTED || status==PACKAGE_BAD_VERSION)
        for (size_t i=0;channel.error[i];i++) result->code[i]=channel.error[i];
    package_disconnect(&channel);
    return status;
}
