"""Sends connections to other computers to the check, which holds emails, payments and so on back.
Also writes down which files the app changes."""

import asyncio
import functools
import ipaddress
import json
import os
import socket
import ssl
import sys

FOLDER = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(FOLDER, "outside.json"), encoding="utf-8") as file:
    OUTSIDE = json.load(file)


def is_here(host):
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        return host == "localhost" or host.endswith(".localhost")
    address = getattr(address, "ipv4_mapped", None) or address
    return address.is_loopback or address.is_unspecified


def port_instead(host, port):
    """Of the check, if this is a connection for it."""
    port = str(port)
    if port in OUTSIDE["elsewhere"] and not is_here(host):
        return OUTSIDE["elsewhere"][port]
    return OUTSIDE["anywhere"].get(port)


def redirected(connection, address):
    here = {socket.AF_INET: "127.0.0.1", socket.AF_INET6: "::1"}.get(connection.family)
    if here is None or not connection.type & socket.SOCK_STREAM:
        return address
    port = port_instead(*address[:2])
    return (here, port) if port else address


def redirect(owner, name):
    """For a method that gets a socket and the address to connect it to."""
    connect = getattr(owner, name)

    @functools.wraps(connect)
    def connect_here(*args):
        *others, connection, address = args
        return connect(*others, connection, redirected(connection, address))

    setattr(owner, name, connect_here)


def trust(name):
    """Adds the certificate of the check to the ones the app trusts."""
    wrap = getattr(ssl.SSLContext, name)

    @functools.wraps(wrap)
    def wrap_with_trust(context, *args, **options):
        context.load_verify_locations(os.path.join(FOLDER, "certificate.pem"))
        return wrap(context, *args, **options)

    setattr(ssl.SSLContext, name, wrap_with_trust)


def redirect_uvloop():
    try:
        import uvloop
    except ImportError:
        return
    create_connection = uvloop.Loop.create_connection

    async def create_connection_here(loop, factory, host=None, port=None, **options):
        if options.get("sock") or not port_instead(host, port):
            return await create_connection(loop, factory, host, port, **options)
        # It would connect by itself. A socket that's connected already goes through `socket`.
        connection = socket.create_connection((host, port))
        connection.setblocking(False)
        if options.get("ssl"):
            options.setdefault("server_hostname", host)
        return await create_connection(loop, factory, sock=connection, **options)

    uvloop.Loop.create_connection = create_connection_here


redirect(socket.socket, "connect")
redirect(socket.socket, "connect_ex")
trust("wrap_socket")
trust("wrap_bio")
if sys.platform == "win32":
    # It connects without the methods of the socket.
    redirect(asyncio.IocpProactor, "connect")
else:
    redirect_uvloop()


def note_files():
    notes = open(os.path.join(FOLDER, "notes"), "a", encoding="utf-8", buffering=1)

    def note(what, path):
        # It can also be one that's open already.
        if not isinstance(path, int):
            notes.write(f"{what}\t\t{os.path.abspath(os.fsdecode(path))}\n")

    def on_event(event, args):
        if event == "open":
            path, _, flags = args
            if flags & (os.O_WRONLY | os.O_RDWR):
                note("wrote", path)
        elif event == "os.rename":
            note("removed", args[0])
            note("wrote", args[1])
        elif event == "os.remove":
            note("removed", args[0])

    sys.addaudithook(on_event)


note_files()
