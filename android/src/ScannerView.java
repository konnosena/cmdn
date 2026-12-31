package app.cmdn;

import android.graphics.ImageFormat;
import android.graphics.SurfaceTexture;
import android.hardware.Camera;
import android.view.TextureView;
import com.google.zxing.BinaryBitmap;
import com.google.zxing.PlanarYUVLuminanceSource;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

// One preview frame at a time. Only the luminance plane goes to the local QR decoder.
@SuppressWarnings("deprecation")
final class ScannerView extends TextureView implements TextureView.SurfaceTextureListener {
    private final Main owner;
    private final ExecutorService decoder = Executors.newSingleThreadExecutor();
    private Camera camera;
    private int width, height, sensorOrientation;
    private boolean stopped;

    ScannerView(Main owner) {
        super(owner);
        this.owner = owner;
        setSurfaceTextureListener(this);
    }

    @Override public void onSurfaceTextureAvailable(SurfaceTexture surface, int w, int h) {
        if (stopped) return;
        try {
            Camera.CameraInfo info = new Camera.CameraInfo();
            int id = 0;
            for (; id < Camera.getNumberOfCameras(); id++) {
                Camera.getCameraInfo(id, info);
                if (info.facing == Camera.CameraInfo.CAMERA_FACING_BACK) break;
            }
            sensorOrientation = info.orientation;
            camera = Camera.open(id);
            Camera.Parameters params = camera.getParameters();
            Camera.Size best = params.getSupportedPreviewSizes().stream()
                .min(java.util.Comparator.comparingInt(s -> Math.abs(s.width - 1280) + Math.abs(s.height - 720))).get();
            width = best.width;
            height = best.height;
            params.setPreviewSize(width, height);
            params.setPreviewFormat(ImageFormat.NV21);
            if (params.getSupportedFocusModes().contains(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE))
                params.setFocusMode(Camera.Parameters.FOCUS_MODE_CONTINUOUS_PICTURE);
            camera.setParameters(params);
            adjust(w,h);
            camera.setPreviewTexture(surface);
            camera.startPreview();
            next();
        } catch (Exception e) {
            owner.home("カメラを開けません。招待の貼り付けも使えます。");
        }
    }

    private void adjust(int w, int h) {
        int angle = (sensorOrientation + 360 - getDisplay().getRotation() * 90) % 360;
        camera.setDisplayOrientation(angle);
        float aspect = angle % 180 == 0 ? (float)width/height : (float)height/width;
        float scale = aspect * h / w;
        android.graphics.Matrix m = new android.graphics.Matrix();
        m.setScale(Math.max(1f,scale), Math.max(1f,1f/scale), w/2f, h/2f);
        setTransform(m);
    }

    private void next() {
        if (camera == null || stopped) return;
        camera.setOneShotPreviewCallback((data, c) -> {
            if (stopped || c != camera) return;
            decoder.execute(() -> {
                try {
                    int side = Math.min(width, height);
                    PlanarYUVLuminanceSource source = new PlanarYUVLuminanceSource(data,width,height,
                        (width-side)/2,(height-side)/2,side,side,false);
                    String value = new QRCodeReader().decode(new BinaryBitmap(new HybridBinarizer(source))).getText();
                    post(() -> { if (!stopped) owner.scanned(value); });
                } catch (Exception ignored) {
                    postDelayed(this::next, 100);
                }
            });
        });
    }

    void stop() {
        stopped = true;
        decoder.shutdownNow();
        if (camera != null) {
            camera.release();
            camera = null;
        }
    }
    @Override public boolean onSurfaceTextureDestroyed(SurfaceTexture surface) { stop(); return true; }
    @Override public void onSurfaceTextureSizeChanged(SurfaceTexture surface, int w, int h) {
        if (camera != null) adjust(w,h);
    }
    @Override public void onSurfaceTextureUpdated(SurfaceTexture surface) {}
}
