#!/usr/bin/env python3
"""Add classes.dex and native lib to an APK created by aapt2 link."""
import sys, zipfile, os

apk_path, dex_path, so_path = sys.argv[1], sys.argv[2], sys.argv[3]
tmp = apk_path + ".tmp"
with zipfile.ZipFile(apk_path, "r") as zin, zipfile.ZipFile(tmp, "w") as zout:
    for item in zin.infolist():
        zout.writestr(item, zin.read(item.filename))
    with open(dex_path, "rb") as f:
        zout.writestr("classes.dex", f.read(), compress_type=zipfile.ZIP_DEFLATED)
    with open(so_path, "rb") as f:
        zout.writestr("lib/arm64-v8a/libullama.so", f.read(), compress_type=zipfile.ZIP_DEFLATED)
os.replace(tmp, apk_path)
