package io.github.matthias_fauconneau.ullama;

import android.database.Cursor;
import android.database.MatrixCursor;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.Locale;

/**
 * Exposes Ullama's internal files directory (scripts, TODO.md, GLB exports, and
 * harness replay logs) to Android's Files app via Storage Access Framework.
 *
 * Avoids anonymous inner classes to stay compatible with R8 8.2.
 */
public class UllamaDocumentsProvider extends DocumentsProvider {
    public static final String AUTHORITY = "io.github.matthias_fauconneau.ullama.documents";
    private static final String ROOT_ID = "ullama_files";

    private static final String[] DEFAULT_ROOT_PROJECTION = new String[] {
        Root.COLUMN_ROOT_ID,
        Root.COLUMN_MIME_TYPES,
        Root.COLUMN_FLAGS,
        Root.COLUMN_ICON,
        Root.COLUMN_TITLE,
        Root.COLUMN_DOCUMENT_ID,
        Root.COLUMN_AVAILABLE_BYTES,
    };

    private static final String[] DEFAULT_DOCUMENT_PROJECTION = new String[] {
        Document.COLUMN_DOCUMENT_ID,
        Document.COLUMN_MIME_TYPE,
        Document.COLUMN_DISPLAY_NAME,
        Document.COLUMN_LAST_MODIFIED,
        Document.COLUMN_FLAGS,
        Document.COLUMN_SIZE,
    };

    @Override
    public boolean onCreate() {
        return true;
    }

    private File getBaseDir() {
        return getContext().getFilesDir();
    }

    private String getDocIdForFile(File file) throws FileNotFoundException {
        try {
            File baseDir = getBaseDir().getCanonicalFile();
            File target = file.getCanonicalFile();
            String basePath = baseDir.getPath();
            String targetPath = target.getPath();
            if (targetPath.equals(basePath)) {
                return ROOT_ID;
            }
            if (targetPath.startsWith(basePath + File.separator)) {
                return ROOT_ID + ":" + targetPath.substring(basePath.length() + 1);
            }
        } catch (IOException ignored) {
            // Fall through to FileNotFoundException.
        }
        throw new FileNotFoundException("Document outside app files directory");
    }

    private File getFileForDocId(String documentId) throws FileNotFoundException {
        File baseDir;
        try {
            baseDir = getBaseDir().getCanonicalFile();
        } catch (IOException err) {
            throw new FileNotFoundException("Cannot resolve base directory");
        }
        if (ROOT_ID.equals(documentId)) {
            return baseDir;
        }
        String prefix = ROOT_ID + ":";
        if (!documentId.startsWith(prefix)) {
            throw new FileNotFoundException("Unknown document ID: " + documentId);
        }
        String relativePath = documentId.substring(prefix.length());
        File candidate = new File(baseDir, relativePath);
        try {
            File canonical = candidate.getCanonicalFile();
            String basePath = baseDir.getPath();
            String candidatePath = canonical.getPath();
            if (!candidatePath.equals(basePath)
                && !candidatePath.startsWith(basePath + File.separator)) {
                throw new FileNotFoundException("Invalid document path");
            }
            return canonical;
        } catch (IOException err) {
            throw new FileNotFoundException("Cannot resolve document path");
        }
    }

    private String getMimeTypeForFile(File file) {
        if (file.isDirectory()) {
            return Document.MIME_TYPE_DIR;
        }
        String name = file.getName().toLowerCase(Locale.US);
        if (name.endsWith(".ulam") || name.endsWith(".md") || name.endsWith(".jsonl")
            || name.endsWith(".log") || name.endsWith(".txt")) {
            return "text/plain";
        }
        if (name.endsWith(".glb")) {
            return "model/gltf-binary";
        }
        if (name.endsWith(".gltf")) {
            return "model/gltf+json";
        }
        int lastDot = name.lastIndexOf('.');
        if (lastDot >= 0 && lastDot < name.length() - 1) {
            String ext = name.substring(lastDot + 1);
            String detected = MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
            if (detected != null) {
                return detected;
            }
        }
        return "application/octet-stream";
    }

    private void includeFile(MatrixCursor cursor, File file) throws FileNotFoundException {
        if (!file.exists()) {
            return;
        }
        int flags = 0;
        if (file.isDirectory()) {
            if (file.canWrite()) {
                flags |= Document.FLAG_DIR_SUPPORTS_CREATE;
            }
        } else if (file.canWrite()) {
            flags |= Document.FLAG_SUPPORTS_WRITE;
        }
        if (file.canWrite() && !file.equals(getBaseDir())) {
            flags |= Document.FLAG_SUPPORTS_DELETE | Document.FLAG_SUPPORTS_RENAME;
        }
        String docId = getDocIdForFile(file);
        String displayName = ROOT_ID.equals(docId) ? "Ullama" : file.getName();
        MatrixCursor.RowBuilder row = cursor.newRow();
        row.add(Document.COLUMN_DOCUMENT_ID, docId);
        row.add(Document.COLUMN_MIME_TYPE, getMimeTypeForFile(file));
        row.add(Document.COLUMN_DISPLAY_NAME, displayName);
        row.add(Document.COLUMN_LAST_MODIFIED, file.lastModified());
        row.add(Document.COLUMN_FLAGS, flags);
        row.add(Document.COLUMN_SIZE, file.length());
    }

    @Override
    public Cursor queryRoots(String[] projection) throws FileNotFoundException {
        String[] resolvedProjection = projection != null ? projection : DEFAULT_ROOT_PROJECTION;
        MatrixCursor result = new MatrixCursor(resolvedProjection);
        File baseDir = getBaseDir();
        MatrixCursor.RowBuilder row = result.newRow();
        row.add(Root.COLUMN_ROOT_ID, ROOT_ID);
        row.add(Root.COLUMN_MIME_TYPES, "*/*");
        row.add(
            Root.COLUMN_FLAGS,
            Root.FLAG_LOCAL_ONLY | Root.FLAG_SUPPORTS_CREATE | Root.FLAG_SUPPORTS_IS_CHILD
        );
        row.add(Root.COLUMN_ICON, getContext().getApplicationInfo().icon);
        row.add(Root.COLUMN_TITLE, "Ullama");
        row.add(Root.COLUMN_DOCUMENT_ID, getDocIdForFile(baseDir));
        row.add(Root.COLUMN_AVAILABLE_BYTES, baseDir.getFreeSpace());
        return result;
    }

    @Override
    public Cursor queryDocument(String documentId, String[] projection)
        throws FileNotFoundException {
        String[] resolvedProjection = projection != null ? projection : DEFAULT_DOCUMENT_PROJECTION;
        MatrixCursor result = new MatrixCursor(resolvedProjection);
        includeFile(result, getFileForDocId(documentId));
        return result;
    }

    @Override
    public Cursor queryChildDocuments(
        String parentDocumentId,
        String[] projection,
        String sortOrder
    ) throws FileNotFoundException {
        String[] resolvedProjection = projection != null ? projection : DEFAULT_DOCUMENT_PROJECTION;
        MatrixCursor result = new MatrixCursor(resolvedProjection);
        File parent = getFileForDocId(parentDocumentId);
        File[] children = parent.listFiles();
        if (children != null) {
            for (int index = 0; index < children.length; index++) {
                includeFile(result, children[index]);
            }
        }
        return result;
    }

    @Override
    public ParcelFileDescriptor openDocument(
        String documentId,
        String mode,
        CancellationSignal signal
    ) throws FileNotFoundException {
        File file = getFileForDocId(documentId);
        int parsedMode = ParcelFileDescriptor.parseMode(mode);
        return ParcelFileDescriptor.open(file, parsedMode);
    }

    @Override
    public String createDocument(String parentDocumentId, String mimeType, String displayName)
        throws FileNotFoundException {
        File parent = getFileForDocId(parentDocumentId);
        if (!parent.isDirectory()) {
            throw new FileNotFoundException("Parent is not a directory");
        }
        File target = new File(parent, displayName);
        if (Document.MIME_TYPE_DIR.equals(mimeType)) {
            if (!target.mkdir()) {
                throw new FileNotFoundException("Failed to create directory: " + displayName);
            }
        } else {
            try {
                if (!target.createNewFile()) {
                    throw new FileNotFoundException("File already exists: " + displayName);
                }
            } catch (IOException err) {
                throw new FileNotFoundException("Failed to create file: " + displayName);
            }
        }
        return getDocIdForFile(target);
    }

    @Override
    public void deleteDocument(String documentId) throws FileNotFoundException {
        File target = getFileForDocId(documentId);
        if (!deleteRecursively(target)) {
            throw new FileNotFoundException("Failed to delete document");
        }
    }

    private boolean deleteRecursively(File target) {
        if (target.isDirectory()) {
            File[] children = target.listFiles();
            if (children != null) {
                for (int index = 0; index < children.length; index++) {
                    if (!deleteRecursively(children[index])) {
                        return false;
                    }
                }
            }
        }
        return target.delete();
    }

    @Override
    public String renameDocument(String documentId, String displayName)
        throws FileNotFoundException {
        File source = getFileForDocId(documentId);
        File parent = source.getParentFile();
        if (parent == null) {
            throw new FileNotFoundException("Cannot rename root directory");
        }
        File target = new File(parent, displayName);
        if (!source.renameTo(target)) {
            throw new FileNotFoundException("Failed to rename document");
        }
        return getDocIdForFile(target);
    }

    @Override
    public boolean isChildDocument(String parentDocumentId, String documentId) {
        if (ROOT_ID.equals(parentDocumentId)) {
            return ROOT_ID.equals(documentId) || documentId.startsWith(ROOT_ID + ":");
        }
        return documentId.startsWith(parentDocumentId + File.separator);
    }
}
