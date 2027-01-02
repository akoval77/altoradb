"""One v12 H per session. Local command operations send no frames."""
import signal

from package_peer import server


if __name__ == "__main__":
    signal.alarm(15)
    for profile in ("cp1251", "utf16le"):
        with server(profile) as (peer,):
            peer.done(0)
    print("PASS API public client and v12 handshake")
