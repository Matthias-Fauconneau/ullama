#!/usr/bin/env python3
"""Generate AndroidManifest.xml for ullama based on Cargo.toml metadata."""
import os
import sys

output_path = sys.argv[1]
version_code = os.environ.get("ULLAMA_VERSION_CODE", "1").strip()
version_name = os.environ.get("ULLAMA_VERSION_NAME", "0.1.0").strip()
debuggable = os.environ.get("ULLAMA_DEBUGGABLE", "true").strip().lower()

if not version_code.isdigit() or int(version_code) < 1:
    sys.exit(f"Invalid ULLAMA_VERSION_CODE: {version_code!r} (must be a positive integer)")
if debuggable not in ("true", "false"):
    sys.exit(f"Invalid ULLAMA_DEBUGGABLE: {debuggable!r} (must be 'true' or 'false')")

manifest = f'''<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="io.github.matthias_fauconneau.ullama"
    android:versionCode="{version_code}"
    android:versionName="{version_name}">

    <uses-sdk android:minSdkVersion="24" android:targetSdkVersion="34" />

    <uses-permission android:name="android.permission.INTERNET" />
    <uses-feature
        android:name="android.hardware.vulkan.version"
        android:required="true"
        android:version="0x00401000" />

    <application
        android:debuggable="{debuggable}"
        android:hasCode="true"
        android:icon="@mipmap/ic_launcher"
        android:roundIcon="@mipmap/ic_launcher_round"
        android:label="Ullama"
        android:extractNativeLibs="true">

        <activity
            android:name=".UllamaActivity"
            android:exported="true"
            android:launchMode="singleTask"
            android:configChanges="orientation|keyboardHidden|screenSize">

            <meta-data
                android:name="android.app.lib_name"
                android:value="ullama" />

            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>

            <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:scheme="ullama" android:host="auth" android:pathPrefix="/openrouter" />
            </intent-filter>

            <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:scheme="content" android:mimeType="*/*" />
                <data android:pathPattern=".*\\.ulam" />
                <data android:pathPattern=".*\\.glb" />
                <data android:pathPattern=".*\\.gltf" />
            </intent-filter>

            <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:scheme="file" android:mimeType="*/*" />
                <data android:pathPattern=".*\\.ulam" />
                <data android:pathPattern=".*\\.glb" />
                <data android:pathPattern=".*\\.gltf" />
            </intent-filter>

            <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:mimeType="model/gltf-binary" />
                <data android:mimeType="model/gltf+json" />
            </intent-filter>

            <intent-filter>
                <action android:name="android.intent.action.SEND" />
                <category android:name="android.intent.category.DEFAULT" />
                <data android:mimeType="text/plain" />
            </intent-filter>

        </activity>

        <provider
            android:name="io.github.matthias_fauconneau.ullama.UllamaDocumentsProvider"
            android:authorities="io.github.matthias_fauconneau.ullama.documents"
            android:grantUriPermissions="true"
            android:exported="true"
            android:permission="android.permission.MANAGE_DOCUMENTS">
            <intent-filter>
                <action android:name="android.content.action.DOCUMENTS_PROVIDER" />
            </intent-filter>
        </provider>

    </application>
</manifest>
'''

with open(output_path, 'w') as f:
    f.write(manifest)
