"""HTTPS transport for OKX REST that keeps hostname verification enabled.

Some local DNS resolvers return a gateway address for OKX domains. The
transport tries system DNS first, then known Cloudflare anycast addresses,
while TLS still verifies the certificate against the original OKX hostname.
"""

from __future__ import annotations

import http.client
import io
import socket
import ssl
import urllib.error
from urllib.parse import urlsplit


OKX_API_HOST = "openapi.okx.com"
_FALLBACK_IPS = ("104.26.4.165", "104.26.5.165", "172.67.71.221")


class _PinnedHTTPSConnection(http.client.HTTPSConnection):
    def __init__(self, host: str, connect_ip: str, timeout: float):
        super().__init__(host, timeout=timeout, context=ssl.create_default_context())
        self._connect_ip = connect_ip

    def connect(self) -> None:
        raw_socket = socket.create_connection(
            (self._connect_ip, self.port), self.timeout, self.source_address
        )
        self.sock = self._context.wrap_socket(raw_socket, server_hostname=self.host)


class _ManagedResponse:
    def __init__(self, connection: _PinnedHTTPSConnection, response: http.client.HTTPResponse):
        self._connection = connection
        self._response = response

    def read(self, *args, **kwargs):
        return self._response.read(*args, **kwargs)

    def __enter__(self):
        return self

    def __exit__(self, *_exc):
        self.close()

    def close(self) -> None:
        self._response.close()
        self._connection.close()


def urlopen(request, timeout: float = 12) -> _ManagedResponse:
    """Open an HTTPS request to OKX without trusting a DNS gateway certificate."""
    parsed = urlsplit(request.full_url)
    if parsed.scheme != "https" or parsed.hostname != OKX_API_HOST:
        raise ValueError("OKX transport only allows HTTPS requests to openapi.okx.com.")

    target = parsed.path or "/"
    if parsed.query:
        target += "?" + parsed.query
    candidates: list[str] = []
    try:
        candidates.extend(
            info[4][0]
            for info in socket.getaddrinfo(parsed.hostname, parsed.port or 443, type=socket.SOCK_STREAM)
        )
    except OSError:
        pass
    candidates.extend(_FALLBACK_IPS)

    last_error: OSError | None = None
    for connect_ip in dict.fromkeys(candidates):
        connection = _PinnedHTTPSConnection(parsed.hostname, connect_ip, timeout)
        try:
            connection.request(
                request.get_method(),
                target,
                body=request.data,
                headers=dict(request.header_items()),
            )
            response = connection.getresponse()
            if response.status >= 400:
                body = response.read()
                error = urllib.error.HTTPError(
                    request.full_url,
                    response.status,
                    response.reason,
                    response.headers,
                    io.BytesIO(body),
                )
                connection.close()
                raise error
            return _ManagedResponse(connection, response)
        except urllib.error.HTTPError:
            raise
        except (OSError, http.client.HTTPException) as exc:
            last_error = exc
            connection.close()

    if last_error:
        raise last_error
    raise OSError("No usable network addresses were found for OKX.")
