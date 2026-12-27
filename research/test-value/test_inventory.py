import importlib.util
import pathlib
import tempfile
import unittest

spec = importlib.util.spec_from_file_location("inventory", pathlib.Path(__file__).with_name("inventory.py"))
inventory = importlib.util.module_from_spec(spec)
spec.loader.exec_module(inventory)


class InventoryTests(unittest.TestCase):
    def test_records_literal_attributes_with_manifest_package_and_line(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            package = root / "crates" / "directory-name"
            package.mkdir(parents=True)
            (package / "Cargo.toml").write_text('[package]\nname = "package-name"\n')
            (package / "lib.rs").write_text('// #[test]\n#[test]\nfn one() {}\n#[test_case(1)]\n')
            self.assertEqual(list(inventory.inventory(root)), [("package-name", "crates/directory-name/lib.rs", 2)])


if __name__ == "__main__":
    unittest.main()
