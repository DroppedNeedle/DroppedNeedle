"""Unit tests for the DroppedNeedle Python plugin SDK."""

from __future__ import annotations

import dataclasses
import email.message
import io
import unittest
import urllib.error
import urllib.request
from unittest import mock

import droppedneedle_plugin as sdk


class _TrackedStream:
    """In-memory readable stream that tracks reads and close calls."""

    def __init__(self, payload: bytes, *, status: int = 200, headers: dict | None = None, url: str = "") -> None:
        self._buf = io.BytesIO(payload)
        self.status = status
        self.headers = email.message.Message()
        for key, value in (headers or {}).items():
            self.headers[key] = value
        self._url = url
        self.closed = False
        self.bytes_read = 0

    def geturl(self) -> str:
        return self._url

    def read(self, size: int = -1) -> bytes:
        chunk = self._buf.read(size)
        self.bytes_read += len(chunk)
        return chunk

    def close(self) -> None:
        self.closed = True

    def __enter__(self) -> "_TrackedStream":
        return self

    def __exit__(self, *_exc: object) -> bool:
        self.close()
        return False


class HttpClientTests(unittest.TestCase):
    def test_params_preserve_url_fragment(self) -> None:
        seen_urls: list[str] = []

        def fake_urlopen(req: urllib.request.Request, timeout: float = 30.0) -> _TrackedStream:
            seen_urls.append(req.full_url)
            return _TrackedStream(b"ok", url=req.full_url)

        client = sdk.HttpClient("TestAgent/1.0")
        with mock.patch.object(urllib.request, "urlopen", side_effect=fake_urlopen):
            client._send("GET", "https://x.test/a#frag", {"k": "v"}, None, None, None, None, 10.0)
            client._send("GET", "https://x.test/a?p=1#frag", {"k": "v"}, None, None, None, None, 10.0)

        self.assertEqual(
            seen_urls,
            [
                "https://x.test/a?k=v#frag",
                "https://x.test/a?p=1&k=v#frag",
            ],
        )

    def test_headers_content_type_and_user_agent_are_case_insensitive(self) -> None:
        captured: list[dict[str, str]] = []

        def fake_urlopen(req: urllib.request.Request, timeout: float = 30.0) -> _TrackedStream:
            captured.append(dict(req.header_items()))
            return _TrackedStream(b"{}", url=req.full_url)

        client = sdk.HttpClient("DefaultAgent/1.0")
        with mock.patch.object(urllib.request, "urlopen", side_effect=fake_urlopen):
            client._send(
                "POST",
                "https://x.test/json",
                None,
                {"content-type": "application/merge-patch+json", "user-agent": "Custom/2.0"},
                {"a": 1},
                None,
                None,
                10.0,
            )
            client._send(
                "POST",
                "https://x.test/form",
                None,
                {"content-type": "application/vnd.custom+form"},
                None,
                {"k": "v"},
                None,
                10.0,
            )

        json_headers = {k.lower(): v for k, v in captured[0].items()}
        self.assertEqual(
            [k for k in captured[0] if k.lower() == "content-type"],
            ["Content-type"],
        )
        self.assertEqual(json_headers["content-type"], "application/merge-patch+json")
        self.assertEqual(
            [k for k in captured[0] if k.lower() == "user-agent"],
            ["User-agent"],
        )
        self.assertEqual(json_headers["user-agent"], "Custom/2.0")

        form_headers = {k.lower(): v for k, v in captured[1].items()}
        self.assertEqual(
            [k for k in captured[1] if k.lower() == "content-type"],
            ["Content-type"],
        )
        self.assertEqual(form_headers["content-type"], "application/vnd.custom+form")

    def test_max_bytes_bounds_reads_and_closes_stream(self) -> None:
        self.assertEqual(sdk.DEFAULT_MAX_HTTP_BYTES, 64 * 1024 * 1024)
        self.assertIn("DEFAULT_MAX_HTTP_BYTES", sdk.__all__)

        client = sdk.HttpClient("TestAgent/1.0", max_bytes=8)

        # Exact limit succeeds.
        exact = _TrackedStream(b"12345678", headers={"Content-Length": "8"}, url="https://x.test/exact")
        with mock.patch.object(urllib.request, "urlopen", return_value=exact):
            res = client._send("GET", "https://x.test/exact", None, None, None, None, None, 10.0)
        self.assertEqual(res.content, b"12345678")
        self.assertTrue(exact.closed)

        # Declared Content-Length over limit fails before reading any body bytes.
        declared = _TrackedStream(b"x" * 100, headers={"Content-Length": "100"}, url="https://x.test/big")
        with mock.patch.object(urllib.request, "urlopen", return_value=declared):
            with self.assertRaises(ValueError):
                client._send("GET", "https://x.test/big", None, None, None, None, None, 10.0)
        self.assertEqual(declared.bytes_read, 0)
        self.assertTrue(declared.closed)

        # Chunked/no-CL stream over limit stops at max_bytes + 1 and closes stream.
        chunked = _TrackedStream(b"y" * 200, url="https://x.test/chunked")
        with mock.patch.object(urllib.request, "urlopen", return_value=chunked):
            with self.assertRaises(ValueError):
                client._send("GET", "https://x.test/chunked", None, None, None, None, None, 10.0)
        self.assertEqual(chunked.bytes_read, 9)
        self.assertTrue(chunked.closed)

        # HEAD and 304 responses carrying Content-Length > max_bytes with empty bodies succeed.
        head_big = _TrackedStream(b"", headers={"Content-Length": "100000000"}, url="https://x.test/flac")
        with mock.patch.object(urllib.request, "urlopen", return_value=head_big):
            res = client._send("HEAD", "https://x.test/flac", None, None, None, None, None, 10.0)
        self.assertEqual(res.status_code, 200)
        self.assertEqual(res.content, b"")
        self.assertEqual(res.headers.get("Content-Length"), "100000000")
        self.assertTrue(head_big.closed)

        fp_304 = _TrackedStream(b"", status=304)
        hdrs_304 = email.message.Message()
        hdrs_304["Content-Length"] = "100000000"
        err_304 = urllib.error.HTTPError("https://x.test/cached", 304, "Not Modified", hdrs_304, fp_304)
        with mock.patch.object(urllib.request, "urlopen", side_effect=err_304):
            res = client._send("GET", "https://x.test/cached", None, None, None, None, None, 10.0)
        self.assertEqual(res.status_code, 304)
        self.assertEqual(res.content, b"")
        self.assertTrue(fp_304.closed)

        # Non-positive max_bytes is rejected before dialing.
        with mock.patch.object(urllib.request, "urlopen") as urlopen_mock:
            with self.assertRaises(ValueError):
                client._send("GET", "https://x.test/neg", None, None, None, None, None, 10.0, 0)
            with self.assertRaises(ValueError):
                client._send("GET", "https://x.test/neg", None, None, None, None, None, 10.0, -5)
            urlopen_mock.assert_not_called()

    def test_http_error_closes_stream_on_read_overflow_and_none_fp(self) -> None:
        client = sdk.HttpClient("TestAgent/1.0", max_bytes=8)

        # Normal 404 body is read and underlying fp is closed.
        fp_ok = _TrackedStream(b"notfound")
        hdrs = email.message.Message()
        err_ok = urllib.error.HTTPError("https://x.test/404", 404, "Not Found", hdrs, fp_ok)
        with mock.patch.object(urllib.request, "urlopen", side_effect=err_ok):
            res = client._send("GET", "https://x.test/404", None, None, None, None, None, 10.0)
        self.assertEqual(res.status_code, 404)
        self.assertEqual(res.content, b"notfound")
        self.assertTrue(fp_ok.closed)

        # Oversized 500 body raises ValueError and still closes fp.
        fp_big = _TrackedStream(b"z" * 100)
        err_big = urllib.error.HTTPError("https://x.test/500", 500, "Server Error", hdrs, fp_big)
        with mock.patch.object(urllib.request, "urlopen", side_effect=err_big):
            with self.assertRaises(ValueError):
                client._send("GET", "https://x.test/500", None, None, None, None, None, 10.0)
        self.assertEqual(fp_big.bytes_read, 9)
        self.assertTrue(fp_big.closed)

        # HTTPError with fp=None returns empty bytes cleanly.
        err_none = urllib.error.HTTPError("https://x.test/502", 502, "Bad Gateway", hdrs, None)
        with mock.patch.object(urllib.request, "urlopen", side_effect=err_none):
            res = client._send("GET", "https://x.test/502", None, None, None, None, None, 10.0)
        self.assertEqual(res.status_code, 502)
        self.assertEqual(res.content, b"")


class WireContractTests(unittest.TestCase):
    def test_pruned_v2_symbols_and_exact_rust_wire_shapes(self) -> None:
        self.assertFalse(hasattr(sdk, "MountDiagnosis"))
        self.assertNotIn("MountDiagnosis", sdk.__all__)

        self.assertEqual(
            tuple(f.name for f in dataclasses.fields(sdk.ServiceStatus)),
            ("status", "message"),
        )
        self.assertEqual(
            tuple(f.name for f in dataclasses.fields(sdk.DownloadTaskStatus)),
            (
                "status",
                "files_total",
                "files_completed",
                "bytes_downloaded",
                "error",
                "succeeded_filenames",
                "has_active_transfer",
                "queue_position_start",
                "queue_position_end",
            ),
        )
        self.assertEqual(
            tuple(f.name for f in dataclasses.fields(sdk.DownloadMaterialization)),
            (
                "state",
                "workspace_path",
                "file_paths",
                "mount_healthy",
            ),
        )


if __name__ == "__main__":
    unittest.main()
