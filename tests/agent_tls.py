"""Temporary TLS fixture for the Rust adapter test. Never install the CA."""
from pathlib import Path
import socket
import ssl
import subprocess
import tempfile


def openssl(*args):
    subprocess.run(["/usr/bin/openssl", *args], cwd=root, timeout=5,
                   stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, check=True)


with tempfile.TemporaryDirectory() as tmp, socket.socket() as listener:
    root = Path(tmp)
    openssl("req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-nodes", "-subj", "/CN=Rush Test CA", "-days", "1",
            "-addext", "basicConstraints=critical,CA:TRUE", "-out", "ca.pem",
            "-keyout", "ca.key")
    openssl("req", "-new", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256",
            "-nodes", "-subj", "/CN=fixture", "-keyout", "key", "-out", "csr")
    (root / "extensions").write_text("subjectAltName=IP:127.0.0.1\n")
    openssl("x509", "-req", "-in", "csr", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-set_serial", "2", "-extfile", "extensions", "-out", "cert", "-days", "1")
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(root / "cert", root / "key")
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    listener.settimeout(5)
    print(listener.getsockname()[1], root / "ca.pem", flush=True)
    with listener.accept()[0] as sock:
        sock.settimeout(4)
        try:
            ctx.wrap_socket(sock, server_side=True)
        except ssl.SSLError:
            pass
        else:
            raise AssertionError("untrusted certificate accepted")
    with listener.accept()[0] as sock:
        sock.settimeout(4)
        with ctx.wrap_socket(sock, server_side=True) as conn, conn.makefile("rb") as f:
            assert f.readline().startswith(b"POST /chat/completions ")
            for line in iter(f.readline, b"\r\n"):
                if not line:
                    raise EOFError()
                if line.lower().startswith(b"content-length:"):
                    size = int(line.split(b":")[1])
            assert f.read(size)
            body = (b'data: {"choices":[{"index":0,"delta":{"content":"ok"},'
                    b'"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
            conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n"
                         b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(body) + body)
