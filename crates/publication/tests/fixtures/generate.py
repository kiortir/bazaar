"""Независимая проверка совместимости с PyNaCl 1.6.2. Только тестовые ключи.
При повторной генерации libsodium создаст случайные одноразовые ключи конвертов.
В этих примерах все ключи JSON — ASCII, числа целые и нет дробей.
"""
import base64
import hashlib
import json
from pathlib import Path

from nacl.bindings import crypto_aead_xchacha20poly1305_ietf_encrypt
from nacl.public import PrivateKey, SealedBox
from nacl.signing import SigningKey


def canonical(data):
    return json.dumps(data, sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()


def b64(data):
    return base64.b64encode(data).decode("ascii")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def keys(n):
    return SigningKey(bytes([n]) * 32), PrivateKey(bytes([n + 1]) * 32)


def sign(prefix, data):
    return b64(signer.sign(prefix + canonical(data)).signature)


here = Path(__file__).resolve().parent
examples = here.parents[2] / "core/tests/fixtures/transcription/examples"
header = json.loads((examples / "publication.json").read_text("utf-8"))["header"]
body = json.loads((examples / "transcript.json").read_text("utf-8"))
signer, _ = keys(3)
header["signing_key_id"] = digest(bytes(signer.verify_key))
context = canonical(header)
key = bytes(range(32))
nonce = bytes(range(24))
encrypted = crypto_aead_xchacha20poly1305_ietf_encrypt(
    canonical(body), b"kiotalk/transcript/v1" + context, nonce, key
)
result = {"header": header, "nonce": b64(nonce), "digest": digest(encrypted)}
result["signature"] = sign(b"kiotalk/result/v1", result)
result["ciphertext"] = b64(encrypted)
result["boxes"] = []
for suffix, number in [("a", 1), ("b", 3)]:
    _, secret = keys(number)
    sealed = SealedBox(secret.public_key).encrypt(key + hashlib.sha256(context).digest())
    envelope = {
        "account_id": "person-" + suffix,
        "device_id": "pc-" + suffix,
        "key_id": digest(bytes(secret.public_key)),
        "sender_key_id": header["signing_key_id"],
        "header_hash": digest(context),
        "sealed_key": b64(sealed),
    }
    envelope["signature"] = sign(b"kiotalk/box/v1", envelope)
    result["boxes"].append(envelope)
(here / "libsodium.json").write_bytes(json.dumps(result, indent=2).encode() + b"\n")
