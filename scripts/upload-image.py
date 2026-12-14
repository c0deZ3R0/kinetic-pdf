# Stream an agent-readable image to the local Kinetic broker without base64.
# PATH: scripts/upload-image.py
# CONSUMED BY: native clients or agents via uv run; outputs an MCP image reference.

import argparse
import http.client
import json
import os
from pathlib import Path
import re
import stat
import sys

CHUNK = 1024 * 1024


def upload(path, target):
    endpoint = re.fullmatch(r"http://127\.0\.0\.1:([0-9]{1,5})/mcp", os.environ.get("KINETIC_MCP_URL", ""))
    token = os.environ.get("KINETIC_MCP_TOKEN", "")
    if not endpoint or not 1 <= int(endpoint[1]) <= 65535 or not re.fullmatch(r"[0-9a-fA-F]{64}", token):
        raise ValueError("Set KINETIC_MCP_URL and KINETIC_MCP_TOKEN from Assistant access")
    if not isinstance(target, dict) or not target.get("instance"):
        raise ValueError("Expected the current document target from kinetic_inspect")
    # No proxy, redirects, or token in argv. Only the caller opens the file.
    conn = http.client.HTTPConnection("127.0.0.1", int(endpoint[1]), timeout=40)
    upload_id = None
    try:
        with path.open("rb") as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or not 0 < info.st_size <= 32 * CHUNK:
                raise ValueError("Expected a regular image file of 1 byte to 32 MiB")
            meta = dict(window_id=target["instance"], target=target, total_bytes=info.st_size, offset=0)
            while meta["offset"] < info.st_size:
                block = stream.read(min(CHUNK, info.st_size - meta["offset"]))
                if not block or os.fstat(stream.fileno()).st_mtime_ns != info.st_mtime_ns:
                    raise ValueError("File changed during upload")
                conn.request("POST", "/image-chunk", body=block, headers={
                    "Authorization": "Bearer " + token,
                    "Content-Type": "application/octet-stream",
                    "Kinetic-Upload": json.dumps(meta, separators=(",", ":")),
                })
                response = conn.getresponse()
                if response.status != 200:
                    raise ValueError(f"Image transfer refused (HTTP {response.status})")
                reply = json.loads(response.read(65536))
                if "error" in reply:
                    raise ValueError(reply["error"]["message"])
                receipt = reply["data"]["value"]
                offset = meta["offset"] + len(block)
                if (receipt["next_offset"] != offset or receipt["complete"] != (offset == info.st_size)
                        or (upload_id and receipt["upload_id"] != upload_id)):
                    raise ValueError("Unexpected upload receipt")
                upload_id = receipt["upload_id"]
                meta.update(offset=offset, upload_id=upload_id)
        return {"format": "upload", "upload_id": upload_id}
    except Exception:
        if upload_id:
            print("To release the transfer use kinetic_content:", json.dumps({"operation": "cancel_upload", "upload_id": upload_id}), file=sys.stderr)
        raise
    finally:
        conn.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description="Stream an image to Kinetic and return a single-use MCP image reference.")
    parser.add_argument("image", type=Path)
    parser.add_argument("--target", type=json.loads, required=True, help="Current document target as JSON")
    args = parser.parse_args()
    try:
        print(json.dumps(upload(args.image, args.target)))
    except (OSError, ValueError, KeyError, TypeError, http.client.HTTPException) as error:
        sys.exit(f"Upload failed: {error}")
