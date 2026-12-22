package dev.gpui.android;

import android.content.Context;
import android.database.Cursor;
import android.net.Uri;
import android.provider.OpenableColumns;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.UUID;

/** Turns what other applications share (a {@code content:} link) into files. */
public final class Content {
    private static final long STALE_MILLIS = 10 * 60 * 1000;

    private Content() {}

    /**
     * Copies {@code uri} under its own name to a new folder of {@code dir}, whose old copies go away.
     * Slow: not for the UI thread.
     */
    public static File copy(Context context, Uri uri, File dir, long maxBytes) throws IOException {
        // A `file:` link could name one of the application's own private files.
        if (!"content".equals(uri.getScheme())) {
            throw new IOException("not shared content");
        }
        prune(dir);
        File folder = new File(dir, UUID.randomUUID().toString());
        File file = new File(folder, name(context, uri));
        if (!folder.mkdirs()) {
            throw new IOException("no room for a copy");
        }
        try (InputStream in = context.getContentResolver().openInputStream(uri);
                OutputStream out = new FileOutputStream(file)) {
            if (in == null) {
                throw new IOException("nothing to read");
            }
            byte[] buffer = new byte[64 * 1024];
            long total = 0;
            for (int read = in.read(buffer); read >= 0; read = in.read(buffer)) {
                total += read;
                if (total > maxBytes) {
                    throw new IOException("too large");
                }
                out.write(buffer, 0, read);
            }
        } catch (IOException | RuntimeException e) {
            delete(folder);
            throw e instanceof IOException ? (IOException) e : new IOException(e);
        }
        return file;
    }

    private static String name(Context context, Uri uri) {
        String name = null;
        try (Cursor found =
                context.getContentResolver()
                        .query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (found != null && found.moveToFirst()) {
                name = found.getString(0);
            }
        } catch (RuntimeException e) {
            // Some applications share content without describing it.
        }
        name = name == null ? "" : name.replaceAll("[\\p{Cntrl}<>:\"/\\\\|?*]", "_").trim();
        name = name.replaceAll("^\\.+", "");
        if (name.length() > 120) {
            name = name.substring(name.length() - 120);
        }
        if (name.isEmpty()) {
            name = "image";
        }
        if (name.lastIndexOf('.') <= 0) {
            String type = context.getContentResolver().getType(uri);
            String extension = MimeTypeMap.getSingleton().getExtensionFromMimeType(type);
            name = extension == null ? name : name + "." + extension;
        }
        return name;
    }

    private static void prune(File dir) {
        File[] folders = dir.listFiles();
        if (folders == null) {
            return;
        }
        for (File folder : folders) {
            if (folder.lastModified() < System.currentTimeMillis() - STALE_MILLIS) {
                delete(folder);
            }
        }
    }

    private static void delete(File folder) {
        File[] files = folder.listFiles();
        if (files != null) {
            for (File file : files) {
                file.delete();
            }
        }
        folder.delete();
    }
}
