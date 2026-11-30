"""Convert pgvector's binary COPY rows to headerless little-endian f32."""
from array import array
from pathlib import Path
import struct


def unpack(input_path, output_path):
    with input_path.open("rb") as source, output_path.open("wb") as output:
        assert source.read(19) == b"PGCOPY\n\xff\r\n\0" + bytes(8)
        while (columns := source.read(2)) != b"\xff\xff":
            assert columns == b"\0\1"
            length, dimensions, reserved = struct.unpack("!IHH", source.read(8))
            assert dimensions == 384 and length == dimensions * 4 + 4 and reserved == 0
            row = array("f")
            row.frombytes(source.read(dimensions * 4))
            assert len(row) == dimensions
            row.byteswap()
            output.write(row.tobytes())


for name in ("rows", "queries"):
    unpack(Path(f"{name}.copy"), Path(f"{name}.f32"))
