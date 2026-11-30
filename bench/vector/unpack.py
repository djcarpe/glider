"""Convert pgvector's binary COPY files to little-endian float32 matrices."""
from pathlib import Path
import struct

for name in ("rows", "queries"):
    with Path(name + ".copy").open("rb") as source, Path(name + ".f32").open("wb") as dest:
        if source.read(19) != b"PGCOPY\n\xff\r\n\0" + bytes(8):
            raise ValueError("expected a PostgreSQL binary COPY header")
        while (columns := source.read(2)) != b"\xff\xff":
            if columns != b"\0\1":
                raise ValueError("expected one column")
            length, dims, reserved = struct.unpack("!IHH", source.read(8))
            if (length, dims, reserved) != (1540, 384, 0):
                raise ValueError("expected a 384-dimensional pgvector row")
            dest.write(struct.pack("<384f", *struct.unpack("!384f", source.read(1536))))
