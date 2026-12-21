"""Portable checks for the mock benchmark. No build or network required."""

import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import bench_mock


class BenchmarkTests(unittest.TestCase):
    def test_fixed_epub_bytes_and_layout(self):
        with tempfile.TemporaryDirectory() as work:
            a, b = Path(work) / "a.epub", Path(work) / "b.epub"
            bench_mock.fixture(a)
            bench_mock.fixture(b)
            self.assertEqual(a.read_bytes(), b.read_bytes())
            with zipfile.ZipFile(a) as book:
                self.assertEqual(book.namelist()[0], "mimetype")
                self.assertEqual(book.read("mimetype"), b"application/epub+zip")
                self.assertEqual(book.read("c.xhtml").count(b"<p>"), 24)

    def test_export_cannot_truncate_existing_data(self):
        with tempfile.TemporaryDirectory() as work:
            source, out = Path(work) / "book", Path(work) / "out"
            source.write_bytes(b"new")
            with patch.dict(os.environ, BOOKFORGE_BENCH_OUTPUT=str(out)):
                bench_mock.export(source, "BOOKFORGE_BENCH_OUTPUT")
                self.assertEqual(out.read_bytes(), b"new")
                out.write_bytes(b"keep")
                with self.assertRaises(FileExistsError):
                    bench_mock.export(source, "BOOKFORGE_BENCH_OUTPUT")
                self.assertEqual(out.read_bytes(), b"keep")
