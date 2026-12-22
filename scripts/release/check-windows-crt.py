"""Reject Windows release ZIPs containing executables that import the Visual C++
runtime, or that a DLL or manifest file planted beside them could change.

crates/windows-program-linking.rs sets the linker options for the last two."""

import re
import struct
import sys
from zipfile import BadZipFile, ZipFile


VC_RUNTIME = re.compile(
    r"(?:vcruntime.*|msvcp.*|msvcr[0-9]+|concrt.*|vcomp.*|vccorlib.*|ucrtbased)\.dll",
    re.IGNORECASE | re.ASCII,
)


LOAD_LIBRARY_SEARCH_SYSTEM32 = 0x800
# These System32 DLLs can load others that Windows looks for in the program's
# folder first, unless the program loads them after limiting the search in main.
DELAY_LOAD_ONLY = {
    "bcrypt.dll", "credui.dll", "crypt32.dll", "d3d11.dll", "dwmapi.dll", "wintrust.dll", "wtsapi32.dll",
}
RT_MANIFEST = 24
# Windows reads a program's own manifest from this resource ID only.
CREATEPROCESS_MANIFEST_RESOURCE_ID = 1


class PEImage:
    def __init__(self, data):
        self.data = data
        if data[:2] != b"MZ" or len(data) < 64:
            raise ValueError("missing DOS header")
        pe_offset, = struct.unpack_from("<I", data, 0x3C)
        if data[pe_offset:pe_offset + 4] != b"PE\0\0":
            raise ValueError("missing PE signature")

        coff = pe_offset + 4
        section_count, = struct.unpack_from("<H", data, coff + 2)
        optional_size, = struct.unpack_from("<H", data, coff + 16)
        optional = coff + 20
        sections = optional + optional_size
        if sections + 40 * section_count > len(data):
            raise ValueError("truncated PE headers")
        magic, = struct.unpack_from("<H", data, optional)
        if magic == 0x10B:  # PE32
            directory_start, base_offset, base_type = 96, 28, "<I"
            self.dependent_load_flags_offset = 54
        elif magic == 0x20B:  # PE32+
            directory_start, base_offset, base_type = 112, 24, "<Q"
            self.dependent_load_flags_offset = 78
        else:
            raise ValueError("unsupported PE optional header")
        if optional_size < directory_start:
            raise ValueError("truncated PE optional header")
        self.image_base, = struct.unpack_from(base_type, data, optional + base_offset)
        self.header_size, = struct.unpack_from("<I", data, optional + 60)
        if not sections + 40 * section_count <= self.header_size <= len(data):
            raise ValueError("invalid PE header size")
        directory_count, = struct.unpack_from("<I", data, optional + directory_start - 4)
        if directory_start + 8 * directory_count > optional_size:
            raise ValueError("truncated PE data directories")
        self.directories = list(struct.iter_unpack(
            "<II", data[optional + directory_start:optional + directory_start + 8 * directory_count],
        ))

        self.sections = []
        for offset in range(sections, sections + 40 * section_count, 40):
            _, rva, size, file_offset = struct.unpack_from("<IIII", data, offset + 8)
            if size and file_offset + size > len(data):
                raise ValueError("truncated PE section")
            self.sections.append((rva, size, file_offset))

    def file_span(self, rva):
        """Return the file offset and end of the contiguous file-backed span."""
        if 0 < rva < self.header_size:
            return rva, self.header_size
        for start, size, file_offset in self.sections:
            if start <= rva < start + size:
                return file_offset + rva - start, file_offset + size
        raise ValueError(f"unmapped PE RVA 0x{rva:x}")

    def directory(self, index):
        """Return a data directory's relative virtual address and size, or None when it is absent."""
        if index >= len(self.directories) or self.directories[index] == (0, 0):
            return None
        return self.directories[index]

    def dependent_load_flags(self):
        """Return where Windows may look for the DLLs in the import table (0: anywhere)."""
        config = self.directory(10)
        if config is None:
            return 0
        start, limit = self.file_span(config[0])
        # The structure states its own size. The directory's size can differ.
        size, = struct.unpack_from("<I", self.data, start)
        if start + size > limit:
            raise ValueError("truncated PE load configuration")
        offset = self.dependent_load_flags_offset
        if size < offset + 2:
            return 0
        return struct.unpack_from("<H", self.data, start + offset)[0]

    def resource_entries(self, root, limit, table):
        """Yield the ID and offset field of each numbered entry in a resource table."""
        table += root
        if table + 16 > limit:
            raise ValueError("truncated PE resource table")
        named, numbered = struct.unpack_from("<HH", self.data, table + 12)
        entries = table + 16 + 8 * named
        if entries + 8 * numbered > limit:
            raise ValueError("truncated PE resource table")
        yield from struct.iter_unpack("<II", self.data[entries:entries + 8 * numbered])

    def manifest(self):
        """Return the program's embedded manifest, or None when it has none."""
        resources = self.directory(2)
        if resources is None:
            return None
        root, limit = self.file_span(resources[0])
        subtable = 0x80000000
        table = 0
        for wanted in (RT_MANIFEST, CREATEPROCESS_MANIFEST_RESOURCE_ID):
            offset = dict(self.resource_entries(root, limit, table)).get(wanted)
            if offset is None:
                return None
            if not offset & subtable:
                raise ValueError("unexpected PE manifest resource layout")
            table = offset & ~subtable
        # The last level lists languages.
        for _, offset in self.resource_entries(root, limit, table):
            if offset & subtable or root + offset + 16 > limit:
                raise ValueError("unexpected PE manifest resource layout")
            rva, size = struct.unpack_from("<II", self.data, root + offset)
            start, end = self.file_span(rva)
            if start + size > end:
                raise ValueError("truncated PE manifest")
            return bytes(self.data[start:start + size])
        return None

    def dll_name(self, rva):
        start, limit = self.file_span(rva)
        end = self.data.find(b"\0", start, limit)
        if end <= start:
            raise ValueError(f"empty or unterminated DLL name at RVA 0x{rva:x}")
        return self.data[start:end].decode("ascii")

    def dlls(self, directory, descriptor, name_field, *, delay=False):
        if self.directory(directory) is None:
            return
        rva, size = self.directory(directory)
        start, limit = self.file_span(rva)
        end = start + size
        descriptor_size = struct.calcsize(descriptor)
        if not descriptor_size <= size or end > limit:
            raise ValueError(f"invalid PE import directory {directory} bounds")
        for offset in range(start, end - descriptor_size + 1, descriptor_size):
            fields = struct.unpack_from(descriptor, self.data, offset)
            if not any(fields):
                return
            name_rva = fields[name_field]
            if delay:
                attributes = fields[0]
                if attributes == 0:
                    # Legacy delay descriptors store virtual addresses, not RVAs.
                    name_rva -= self.image_base
                elif attributes != 1:
                    raise ValueError("unsupported PE delay-import attributes")
            yield self.dll_name(name_rva)
        raise ValueError(f"unterminated PE import directory {directory}")


def check_exe(binary, data):
    try:
        pe = PEImage(data)
        forbidden = []
        early = []
        for label, dlls in (
            ("import", pe.dlls(1, "<5I", 3)),
            ("delay import", pe.dlls(13, "<8I", 1, delay=True)),
        ):
            for dll in dlls:
                print(f"{binary}: {label}: {dll}")
                basename = dll.replace("\\", "/").rsplit("/", 1)[-1]
                if VC_RUNTIME.fullmatch(basename):
                    forbidden.append(dll)
                if label == "import" and basename.lower() in DELAY_LOAD_ONLY:
                    early.append(dll)
        load_flags = pe.dependent_load_flags()
        manifest = pe.manifest()
    except (ValueError, struct.error) as error:
        print(f"{binary}: cannot check PE imports: {error}", file=sys.stderr)
        return 2
    refusals = []
    if forbidden:
        refusals.append(f"imports the Visual C++ runtime: {', '.join(forbidden)}")
    if early:
        refusals.append(
            f"may load a system DLL planted beside it: {', '.join(early)} must be delay-loaded"
        )
    # Any other bit would let Windows search a folder besides System32.
    if load_flags != LOAD_LIBRARY_SEARCH_SYSTEM32:
        refusals.append(
            f"may load a system DLL planted beside it: DependentLoadFlags is 0x{load_flags:x}, "
            f"not 0x{LOAD_LIBRARY_SEARCH_SYSTEM32:x}"
        )
    if not manifest:
        refusals.append("may use a manifest file planted beside it: it embeds no manifest")
    for refusal in refusals:
        print(f"{binary}: {refusal}", file=sys.stderr)
    if refusals:
        return 1
    print(f"{binary}: loads imports from System32 only and embeds a manifest")
    return 0


def check_zip(path):
    try:
        with ZipFile(path) as archive:
            # Use entries, not names: a ZIP can contain duplicate member names.
            executables = [
                entry for entry in archive.infolist()
                if not entry.is_dir() and entry.filename.lower().endswith(".exe")
            ]
            status = max((
                check_exe(f"{path}:{entry.filename}", archive.read(entry))
                for entry in executables
            ), default=0)
            return status, len(executables)
    except (BadZipFile, OSError, RuntimeError, ValueError) as error:
        print(f"{path}: cannot check Windows release ZIP: {error}", file=sys.stderr)
        return 2, 0


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(f"usage: {sys.argv[0]} <windows-release.zip>...")
    results = [check_zip(path) for path in sys.argv[1:]]
    # The extension ZIP is normally data only; the full asset set must have executables.
    if not any(count for _, count in results):
        print("no executables in Windows release ZIPs", file=sys.stderr)
        sys.exit(2)
    sys.exit(max(status for status, _ in results))
