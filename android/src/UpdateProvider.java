package app.cmdn;

import android.content.*;
import android.content.pm.*;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.provider.Settings;
import java.io.*;
import java.nio.file.Files;
import java.nio.file.StandardCopyOption;
import java.util.Arrays;

// Only the installer receives a temporary read grant for this one private file.
public final class UpdateProvider extends ContentProvider {
    private static final Uri URI = Uri.parse("content://app.cmdn.update/cmdn.apk");
    private static final String MIME = "application/vnd.android.package-archive";
    private static File apk(Context context) { return new File(context.getFilesDir(),"update.apk"); }

    private static long version(Context context, File file) {
        if (!file.isFile()) return 0;
        try {
            PackageManager pm = context.getPackageManager();
            PackageInfo current = pm.getPackageInfo(context.getPackageName(),PackageManager.GET_SIGNING_CERTIFICATES);
            PackageInfo candidate = pm.getPackageArchiveInfo(file.getPath(),PackageManager.GET_SIGNING_CERTIFICATES);
            if (candidate != null && current.packageName.equals(candidate.packageName)
                && candidate.getLongVersionCode() > current.getLongVersionCode()
                && Arrays.equals(current.signingInfo.getApkContentsSigners(), candidate.signingInfo.getApkContentsSigners()))
                return candidate.getLongVersionCode();
        } catch (Exception ignored) {}
        return 0;
    }

    static long available(Context context) { return version(context,apk(context)); }
    static boolean receive(Context context, byte[] packet) throws IOException {
        File temp = File.createTempFile("incoming-", ".apk",context.getFilesDir());
        try {
            try (FileOutputStream output = new FileOutputStream(temp)) {
                output.write(packet,1,packet.length-1);
            }
            if (version(context,temp) <= available(context)) return false;
            Files.move(temp.toPath(),apk(context).toPath(),StandardCopyOption.ATOMIC_MOVE,StandardCopyOption.REPLACE_EXISTING);
            return true;
        } finally {
            temp.delete();
        }
    }
    static void install(Main activity) {
        if (available(activity)==0) return;
        try {
            if (!activity.getPackageManager().canRequestPackageInstalls()) {
                activity.startActivity(new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,Uri.parse("package:"+activity.getPackageName())));
                return;
            }
            activity.startActivity(new Intent(Intent.ACTION_VIEW).setDataAndType(URI,MIME)
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION));
        } catch (RuntimeException e) {
            activity.home("インストーラーを開けませんでした。");
        }
    }
    @Override public boolean onCreate() { return true; }
    @Override public String getType(Uri uri) { return URI.equals(uri) ? MIME : null; }
    @Override public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (!URI.equals(uri) || !"r".equals(mode)) throw new FileNotFoundException();
        return ParcelFileDescriptor.open(apk(getContext()),ParcelFileDescriptor.MODE_READ_ONLY);
    }
    @Override public Cursor query(Uri uri,String[] projection,String selection,String[] args,String order) {
        if (!URI.equals(uri)) return null;
        MatrixCursor result = new MatrixCursor(new String[]{OpenableColumns.DISPLAY_NAME,OpenableColumns.SIZE});
        result.addRow(new Object[]{"cmdn.apk",apk(getContext()).length()});
        return result;
    }
    @Override public Uri insert(Uri u,ContentValues v) { throw new UnsupportedOperationException(); }
    @Override public int delete(Uri u,String s,String[] a) { throw new UnsupportedOperationException(); }
    @Override public int update(Uri u,ContentValues v,String s,String[] a) { throw new UnsupportedOperationException(); }
}
