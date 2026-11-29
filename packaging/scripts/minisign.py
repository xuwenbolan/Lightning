"""Reading and checking the minisign material the Tauri updater uses.

The updater public key in tauri.conf.json and every `.sig` file `tauri build` writes are base64
around minisign's text format. The app verifies an update with exactly this data, so the release
job checks it the same way before anything is published: a signature made with another key, or
over other bytes, would otherwise ship a release that no installed copy accepts.

Only verification is implemented, on public data, so the textbook Ed25519 below (RFC 8032,
section 6) is enough: there is no secret here that timing could leak. The standard library has
no Ed25519, and the release job must not depend on what happens to be installed on a runner.
"""

from __future__ import annotations

import base64
import binascii
import hashlib
from dataclasses import dataclass
from pathlib import Path

__all__ = [
    "MinisignError",
    "PublicKey",
    "Signature",
    "parse_public_key",
    "parse_signature",
    "verify_file",
]


class MinisignError(ValueError):
    """The key or signature is not what minisign / the Tauri CLI writes, or does not verify."""


# Signature algorithm ids. "Ed" signs the file itself, "ED" signs its BLAKE2b-512 digest
# (what current tools write). A public key is always tagged "Ed".
_ALG_LEGACY = b"Ed"
_ALG_PREHASHED = b"ED"


@dataclass(frozen=True)
class PublicKey:
    key_id: bytes  # 8 bytes
    key: bytes  # 32 bytes

    @property
    def key_id_hex(self) -> str:
        # minisign prints the id as a little-endian number, which is what its comments show.
        return self.key_id[::-1].hex().upper()


@dataclass(frozen=True)
class Signature:
    algorithm: bytes
    key_id: bytes
    signature: bytes  # 64 bytes, over the file or its digest
    trusted_comment: str
    global_signature: bytes  # 64 bytes, over `signature` + the trusted comment

    @property
    def key_id_hex(self) -> str:
        return self.key_id[::-1].hex().upper()

    def trusted_field(self, name: str) -> str | None:
        """A `name:value` field of the trusted comment (the Tauri CLI writes tab separated
        `timestamp:`, `file:` and, when it knows it, `version:`)."""
        prefix = name + ":"
        for field in self.trusted_comment.split("\t"):
            if field.startswith(prefix):
                return field[len(prefix) :]
        return None


def _b64(text: str, what: str) -> bytes:
    try:
        return base64.b64decode(text.strip(), validate=True)
    except (binascii.Error, ValueError) as err:
        raise MinisignError(f"{what} is not base64") from err


def _text(blob: bytes, what: str) -> str:
    try:
        return blob.decode("utf-8")
    except UnicodeDecodeError as err:
        raise MinisignError(f"{what} does not decode to text") from err


def parse_public_key(encoded: str) -> PublicKey:
    """`encoded` is the value of `plugins.updater.pubkey`: base64 of the two-line `.pub` file."""
    lines = _text(_b64(encoded, "the public key"), "the public key").splitlines()
    if len(lines) != 2 or not lines[0].startswith("untrusted comment:"):
        raise MinisignError("the public key is not a minisign public key file")
    raw = _b64(lines[1], "the public key body")
    if len(raw) != 42 or raw[:2] != _ALG_LEGACY:
        raise MinisignError("the public key body is not an Ed25519 minisign key")
    return PublicKey(key_id=raw[2:10], key=raw[10:])


def parse_signature(encoded: str) -> Signature:
    """`encoded` is the content of a `.sig` file: base64 of minisign's four-line signature."""
    lines = _text(_b64(encoded, "the signature"), "the signature").splitlines()
    if (
        len(lines) != 4
        or not lines[0].startswith("untrusted comment:")
        or not lines[2].startswith("trusted comment: ")
    ):
        raise MinisignError("the signature is not a minisign signature file")
    raw = _b64(lines[1], "the signature body")
    if len(raw) != 74 or raw[:2] not in (_ALG_LEGACY, _ALG_PREHASHED):
        raise MinisignError("the signature body is not an Ed25519 minisign signature")
    global_signature = _b64(lines[3], "the global signature")
    if len(global_signature) != 64:
        raise MinisignError("the global signature has the wrong length")
    return Signature(
        algorithm=raw[:2],
        key_id=raw[2:10],
        signature=raw[10:],
        trusted_comment=lines[2][len("trusted comment: ") :],
        global_signature=global_signature,
    )


def verify_file(path: Path, signature: Signature, public_key: PublicKey) -> None:
    """Raises MinisignError unless `signature` is `public_key`'s signature over the file."""
    if signature.key_id != public_key.key_id:
        raise MinisignError(
            f"signed with key {signature.key_id_hex}, but the app trusts key "
            f"{public_key.key_id_hex}"
        )
    if signature.algorithm == _ALG_PREHASHED:
        digest = hashlib.blake2b(digest_size=64)
        with path.open("rb") as handle:
            for chunk in iter(lambda: handle.read(1 << 20), b""):
                digest.update(chunk)
        message = digest.digest()
    else:
        message = path.read_bytes()
    if not _ed25519_verify(public_key.key, message, signature.signature):
        raise MinisignError("the signature does not match the file")
    # The trusted comment (it carries the signed version) is only covered by this second one.
    signed_comment = signature.signature + signature.trusted_comment.encode("utf-8")
    if not _ed25519_verify(public_key.key, signed_comment, signature.global_signature):
        raise MinisignError("the trusted comment was changed after signing")


# --- Ed25519 verification (RFC 8032, section 6) -------------------------------------------------

_P = 2**255 - 19
_L = 2**252 + 27742317777372353535851937790883648493
_D = -121665 * pow(121666, _P - 2, _P) % _P
_SQRT_M1 = pow(2, (_P - 1) // 4, _P)


def _recover_x(y: int, sign: int) -> int | None:
    if y >= _P:
        return None
    x2 = (y * y - 1) * pow(_D * y * y + 1, _P - 2, _P) % _P
    if x2 == 0:
        return None if sign else 0
    x = pow(x2, (_P + 3) // 8, _P)
    if (x * x - x2) % _P != 0:
        x = x * _SQRT_M1 % _P
    if (x * x - x2) % _P != 0:
        return None
    if (x & 1) != sign:
        x = _P - x
    return x


_GY = 4 * pow(5, _P - 2, _P) % _P
_GX = _recover_x(_GY, 0)
assert _GX is not None
# Points are (X, Y, Z, T) in extended coordinates.
_G = (_GX, _GY, 1, _GX * _GY % _P)


def _add(p, q):
    a = (p[1] - p[0]) * (q[1] - q[0]) % _P
    b = (p[1] + p[0]) * (q[1] + q[0]) % _P
    c = 2 * p[3] * q[3] * _D % _P
    d = 2 * p[2] * q[2] % _P
    e, f, g, h = b - a, d - c, d + c, b + a
    return (e * f % _P, g * h % _P, f * g % _P, e * h % _P)


def _mul(scalar: int, point):
    result = (0, 1, 1, 0)
    while scalar > 0:
        if scalar & 1:
            result = _add(result, point)
        point = _add(point, point)
        scalar >>= 1
    return result


def _equal(p, q) -> bool:
    return (p[0] * q[2] - q[0] * p[2]) % _P == 0 and (p[1] * q[2] - q[1] * p[2]) % _P == 0


def _decompress(encoded: bytes):
    if len(encoded) != 32:
        return None
    y = int.from_bytes(encoded, "little")
    sign = y >> 255
    y &= (1 << 255) - 1
    x = _recover_x(y, sign)
    if x is None:
        return None
    return (x, y, 1, x * y % _P)


def _ed25519_verify(public_key: bytes, message: bytes, signature: bytes) -> bool:
    if len(public_key) != 32 or len(signature) != 64:
        return False
    a = _decompress(public_key)
    r = _decompress(signature[:32])
    if a is None or r is None:
        return False
    s = int.from_bytes(signature[32:], "little")
    if s >= _L:
        return False
    h = int.from_bytes(hashlib.sha512(signature[:32] + public_key + message).digest(), "little") % _L
    return _equal(_mul(s, _G), _add(r, _mul(h, a)))
