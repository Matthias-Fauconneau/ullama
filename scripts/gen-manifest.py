#!/usr/bin/env python3
"""Generate AndroidManifest.xml for ullama based on Cargo.toml metadata."""
import sys

output_path = sys.argv[1]

manifest = '''<?xml version="1.0" encoding="utf-8"?>
<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="io.github.matthias_fauconneau.ullama">

    <uses-permission android:name="android.permission.INTERNET" />
    <uses-feature
        android:name="android.hardware.vulkan.version"
        android:required="true"
        android:version="0x00401000" />

    <application
        android:hasCode="true"
        android:label="Ullama">

        <activity
            android:name=".UllamaActivity"
            android:exported="true"
            android:launchMode="singleTask">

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
                <data android:pathPattern=".*\\\\.ulam" />
                <data android:pathPattern=".*\\\\.glb" />
                <data android:pathPattern=".*\\\\.gltf" />
            </intent-filter>

            <intent-filter>
                <action android:name="android.intent.action.VIEW" />
                <category android:name="android.intent.category.DEFAULT" />
                <category android:name="android.intent.category.BROWSABLE" />
                <data android:scheme="file" android:mimeType="*/*" />
                <data android:pathPattern=".*\\\\.ulam" />
                <data android:pathPattern=".*\\\\.glb" />
                <data android:pathPattern=".*\\\\.gltf" />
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

    </application>
</manifest>
'''

with open(output_path, 'w') as f:
    f.write(manifest)
