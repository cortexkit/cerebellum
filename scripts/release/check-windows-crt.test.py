"""Exercise the release ZIP checker with small, synthetic PE images."""

from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
from zipfile import ZipFile


CHECKER = Path(__file__).with_name("check-windows-crt.py")


MANIFEST = b"<assembly/>"


def pe_image(*, pe32_plus, imports=(), delay_imports=(), by_address=False,
             load_flags=0x800, config_size=None, manifest=MANIFEST, manifest_type=24, manifest_id=1):
    pe, optional = 0x80, 0x98
    raw, rva = 0x200, 0x1000
    image_base = 0x140000000 if pe32_plus and not by_address else 0x400000
    directory_start = 112 if pe32_plus else 96
    optional_size = directory_start + 16 * 8
    data = bytearray(raw + 0x800)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, pe)
    data[pe:pe + 4] = b"PE\0\0"
    struct.pack_into("<HHIIIHH", data, pe + 4, 0x8664 if pe32_plus else 0x14C,
                     1, 0, 0, 0, optional_size, 2)
    struct.pack_into("<H", data, optional, 0x20B if pe32_plus else 0x10B)
    if pe32_plus:
        struct.pack_into("<Q", data, optional + 24, image_base)
    else:
        struct.pack_into("<I", data, optional + 28, image_base)
    struct.pack_into("<I", data, optional + 60, raw)
    struct.pack_into("<I", data, optional + directory_start - 4, 16)
    struct.pack_into("<8sIIII", data, optional + optional_size,
                     b".rdata", 0x800, rva, 0x800, raw)

    name = 0x200
    for index, table, names, descriptor in (
        (1, 0, imports, "<5I"),
        (13, 0x100, delay_imports, "<8I"),
    ):
        if not names:
            continue
        size = struct.calcsize(descriptor)
        struct.pack_into("<II", data, optional + directory_start + 8 * index,
                         rva + table, (len(names) + 1) * size)
        for dll in names:
            dll_bytes = dll.encode("ascii") + b"\0"
            data[raw + name:raw + name + len(dll_bytes)] = dll_bytes
            address = rva + name
            if index == 1:
                fields = (0, 0, 0, address, 0)
            else:
                fields = (0, image_base + address) if by_address else (1, address)
                fields += (0,) * 6
            struct.pack_into(descriptor, data, raw + table, *fields)
            table += size
            name += len(dll_bytes)
    assert name <= 0x400

    if load_flags is not None:
        config, flags_offset = 0x400, 78 if pe32_plus else 54
        struct.pack_into("<II", data, optional + directory_start + 8 * 10, rva + config, 0x40)
        struct.pack_into("<I", data, raw + config, 0x100 if config_size is None else config_size)
        struct.pack_into("<H", data, raw + config + flags_offset, load_flags)
    if manifest is not None:
        # One entry each for type, ID and language, then the data entry.
        resources, text = 0x500, 0x600
        struct.pack_into("<II", data, optional + directory_start + 8 * 2, rva + resources, 0x200)
        for level, (number, target) in enumerate((
            (manifest_type, 0x80000018), (manifest_id, 0x80000030), (1033, 0x48),
        )):
            struct.pack_into("<HHII", data, raw + resources + 0x18 * level + 12, 0, 1, number, target)
        struct.pack_into("<II", data, raw + resources + 0x48, rva + text, len(manifest))
        data[raw + text:raw + text + len(manifest)] = manifest
    return data


class WindowsReleaseCrtTests(unittest.TestCase):
    def check(self, *members, extension=None):
        with tempfile.TemporaryDirectory() as scratch:
            path = Path(scratch) / "windows.zip"
            with ZipFile(path, "w") as archive:
                for name, data in members:
                    archive.writestr(name, data)
            archives = [path]
            if extension is not None:
                path = Path(scratch) / "extension.zip"
                with ZipFile(path, "w") as archive:
                    for name, data in extension:
                        archive.writestr(name, data)
                archives.append(path)
            return subprocess.run([sys.executable, CHECKER, *archives], capture_output=True, text=True)

    def assert_refused(self, dll, *, label, **image):
        result = self.check(("helpers/helper.EXE", pe_image(**image)))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn(f":helpers/helper.EXE: {label}: {dll}", result.stdout)
        self.assertIn(f"imports the Visual C++ runtime: {dll}", result.stderr)

    def test_refuses_each_forbidden_family(self):
        for dll in ("VCRUNTIME140_1.dll", "MSVCP140.dll", "msvcr120.dll", "concrt140.dll",
                    "vcomp140.dll", "vccorlib140.dll", "ucrtbaseD.DLL"):
            with self.subTest(dll=dll):
                self.assert_refused(dll, label="import", pe32_plus=True, imports=[dll])

    def test_refuses_rva_and_by_address_delay_loads(self):
        dll = "vcruntime140.dll"
        for pe32_plus in (False, True):
            for by_address in (False, True):
                with self.subTest(pe32_plus=pe32_plus, by_address=by_address):
                    self.assert_refused(dll, label="delay import", pe32_plus=pe32_plus,
                                        by_address=by_address, delay_imports=[dll])

    def test_checks_every_exe_and_allows_system_dlls(self):
        module = pe_image(pe32_plus=True, imports=["KERNEL32.dll", "msvcrt.dll"],
                          delay_imports=["ucrtbase.dll"])
        host = pe_image(pe32_plus=False, imports=["USER32.dll"])
        members = (("ck-cerebellum.exe", module), ("ck-cerebellum-native-host.exe", host),
                   ("THIRD-PARTY-NOTICES.md", b"fixture notices"))
        extension = [("manifest.json", b"{}"), ("THIRD-PARTY-NOTICES.md", b"fixture notices")]
        result = self.check(*members, extension=extension)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for line in ("ck-cerebellum.exe: import: KERNEL32.dll",
                     "ck-cerebellum.exe: import: msvcrt.dll",
                     "ck-cerebellum.exe: delay import: ucrtbase.dll",
                     "ck-cerebellum-native-host.exe: import: USER32.dll"):
            self.assertIn(line, result.stdout)
        helper = pe_image(pe32_plus=True, delay_imports=["vcruntime140_1.dll"])
        result = self.check(*members, extension=[*extension, ("helpers/extra.exe", helper)])
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("extension.zip:helpers/extra.exe: imports the Visual C++ runtime: vcruntime140_1.dll",
                      result.stderr)

    def test_refuses_imports_that_may_come_from_outside_system32(self):
        for pe32_plus in (False, True):
            # 0x200 is the program's own folder; adding it undoes the protection.
            for image, shown in (({"load_flags": None}, "0x0"), ({"load_flags": 0}, "0x0"),
                                 ({"load_flags": 0x200}, "0x200"), ({"load_flags": 0xA00}, "0xa00"),
                                 # The flag lies past the end of a shorter, older structure.
                                 ({"config_size": 78 if pe32_plus else 54}, "0x0")):
                with self.subTest(pe32_plus=pe32_plus, **image):
                    result = self.check(("helper.exe", pe_image(pe32_plus=pe32_plus, **image)))
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn(f"helper.exe: may load a system DLL planted beside it: "
                                  f"DependentLoadFlags is {shown}, not 0x800", result.stderr)
                    self.assertNotIn("manifest", result.stderr)

    def test_allows_some_system_dlls_only_when_delay_loaded(self):
        for dll in ("bcrypt.dll", "credui.dll", "crypt32.dll", "D3D11.DLL", "dwmapi.dll", "WINTRUST.dll",
                    "wtsapi32.dll"):
            with self.subTest(dll=dll):
                result = self.check(("helper.exe", pe_image(pe32_plus=True, imports=[dll])))
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn(f"helper.exe: may load a system DLL planted beside it: "
                              f"{dll} must be delay-loaded", result.stderr)
                result = self.check(("helper.exe", pe_image(pe32_plus=True, delay_imports=[dll])))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_refuses_a_missing_or_unused_manifest(self):
        for pe32_plus in (False, True):
            # Windows ignores a manifest stored under another type or ID.
            for image in ({"manifest": None}, {"manifest": b""}, {"manifest_type": 16}, {"manifest_id": 2}):
                with self.subTest(pe32_plus=pe32_plus, **image):
                    result = self.check(("helper.exe", pe_image(pe32_plus=pe32_plus, **image)))
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn("helper.exe: may use a manifest file planted beside it", result.stderr)
                    self.assertNotIn("DependentLoadFlags", result.stderr)

    def test_reports_every_reason_and_fails_for_one_bad_program(self):
        bad = pe_image(pe32_plus=True, imports=["vcruntime140.dll"], load_flags=0, manifest=None)
        result = self.check(("good.exe", pe_image(pe32_plus=True)), ("bad.exe", bad))
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        for reason in ("imports the Visual C++ runtime", "DependentLoadFlags is 0x0", "embeds no manifest"):
            self.assertIn(reason, result.stderr)
        self.assertNotIn("good.exe", result.stderr)

    def test_refuses_truncated_load_configuration_and_resources(self):
        oversized = pe_image(pe32_plus=True, config_size=0x1000)
        crowded = pe_image(pe32_plus=True)
        struct.pack_into("<H", crowded, 0x200 + 0x500 + 14, 0xFFFF)
        for data, reason in ((oversized, "truncated PE load configuration"),
                             (crowded, "truncated PE resource table"),
                             (pe_image(pe32_plus=True, manifest=b"x" * 0x201), "truncated PE manifest")):
            with self.subTest(reason=reason):
                result = self.check(("helper.exe", bytes(data[:0x200 + 0x800])))
                self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
                self.assertIn(reason, result.stderr)

    def test_refuses_missing_or_malformed_executables(self):
        result = self.check(("README.txt", b"not an executable"))
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("no executables in Windows release ZIP", result.stderr)
        result = self.check(("bad.exe", b"MZ"))
        self.assertEqual(result.returncode, 2, result.stdout + result.stderr)
        self.assertIn("cannot check PE imports: missing DOS header", result.stderr)


if __name__ == "__main__":
    unittest.main(verbosity=2)
