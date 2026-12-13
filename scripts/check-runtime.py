"""Check the Windows debug directory and the exact runtime embedded in the app."""

import hashlib
import io
import mmap
import os
from pathlib import Path
import re
import struct
import sys
import tomllib
import zipfile

SCRIPTS = Path(__file__).resolve().parent


def check_debug(image):
    pe = struct.unpack_from('<I', image, 60)[0]
    optional = pe + 24
    if image[pe:pe + 4] != b'PE\0\0' or image[optional:optional + 2] != b'\x0b\x02':
        raise SystemExit('Expected a 64-bit Windows executable')
    rva, size = struct.unpack_from('<II', image, optional + 112 + 6 * 8)
    if not size:
        return
    sections = struct.unpack_from('<H', image, pe + 6)[0]
    table = optional + struct.unpack_from('<H', image, pe + 20)[0]
    for index in range(sections):
        start, length, offset = struct.unpack_from('<III', image, table + index * 40 + 12)
        if start <= rva and rva + size <= start + length:
            directory = offset + rva - start
            break
    else:
        raise SystemExit('Invalid PE debug directory')
    if size % 28:
        raise SystemExit('Malformed debug entry')
    for entry in range(directory, directory + size, 28):
        kind, length, _, offset = struct.unpack_from('<IIII', image, entry + 12)
        if kind == 2:
            record = image[offset:offset + length]
            if not record.startswith(b'RSDS') or not re.fullmatch(rb'[^\\/:\x00]+\.pdb\x00+', record[24:], re.I):
                raise SystemExit('Unexpected CodeView record or embedded PDB path')


def runtime(image):
    pin = tomllib.loads((SCRIPTS.parent / 'vod/runtime-pin.toml').read_text(encoding='utf-8'))
    # A ZIP without a comment ends at the 22-byte end-of-central-directory record.
    pos = image.find(b'PK\x05\x06', pin['size'] - 22)
    while pos >= 0:
        end = pos + 22
        blob = image[end - pin['size']:end]
        if hashlib.sha256(blob).hexdigest() == pin['sha256']:
            return zipfile.ZipFile(io.BytesIO(blob))
        pos = image.find(b'PK\x05\x06', pos + 1)
    raise SystemExit('Pinned NeMo-Speech archive not found in executable')


def scan(archive):
    allowed = {s for s in (SCRIPTS / 'runtime-scan-allow.txt').read_bytes().splitlines() if s and not s.startswith(b'#')}
    paths = re.compile(rb'(?<![a-z0-9])[a-z]:[\\/](?!/)|[\\/](?:Users|home|\.cargo|\.rustup)[\\/]|runneradmin|\.pdb\b|rustlib[\\/]src', re.I)
    identities = [s.strip().lower() for s in os.environ['RELEASE_SCAN_IDENTITIES'].split(',') if s.strip()]
    if not identities:
        raise SystemExit('No scan identities')
    needles = [s.encode(encoding) for s in identities for encoding in ('utf-8', 'utf-16le')]
    seen = set()
    for name in archive.namelist():
        data = archive.read(name)
        lower = data.lower()
        if name.lower().endswith('.pdb') or any(s in lower for s in needles):
            raise SystemExit('Unexpected identity or debug file in runtime')
        for match in re.finditer(rb'[ -~]{6,}|(?:[ -~]\x00){6,}', data):
            text = match.group().replace(b'\0', b'')
            if paths.search(text):
                if text not in allowed:
                    raise SystemExit(f'Unreviewed path in {name} at {match.start()}')
                seen.add(text)
    if seen != allowed:
        raise SystemExit('Stale runtime allow-list entries')
    print(f'Runtime SHA-256 verified; {len(archive.namelist())} files, {len(seen)} reviewed vendor strings, no new matches')


if __name__ == '__main__':
    with open(sys.argv[1], 'rb') as exe, mmap.mmap(exe.fileno(), 0, access=mmap.ACCESS_READ) as image:
        check_debug(image)
        with runtime(image) as archive:
            scan(archive)
