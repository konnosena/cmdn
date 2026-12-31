package app.cmdn;

import android.app.*;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.IBinder;

/** Keeps the process and its connection alive while the app is in the background, with the notification Android requires. */
public final class SessionService extends Service {
    private static final String CHANNEL = "session", STOP = "app.cmdn.STOP";
    private static final int ID = 1;
    // Stopping a service before it calls startForeground crashes the app, so a stop that comes
    // too early waits for onStartCommand.
    private static boolean running, wanted;
    private static String text = "PCに接続中";

    static void show(Context c, String text) {
        SessionService.text = text;
        wanted = true;
        c.startForegroundService(new Intent(c, SessionService.class));
    }
    /** A new text for the notification. */
    static void update(Context c, String text) {
        SessionService.text = text;
        if (running) c.getSystemService(NotificationManager.class).notify(ID, notification(c));
    }
    static void stop(Context c) {
        wanted = false;
        if (running) c.stopService(new Intent(c, SessionService.class));
    }
    private static Notification notification(Context c) {
        NotificationManager manager = c.getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(CHANNEL, "アプリから操作", NotificationManager.IMPORTANCE_LOW));
        // As the launcher does: back to the open window, not a new one.
        Intent launch = new Intent(c, Main.class).setAction(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED);
        PendingIntent open = PendingIntent.getActivity(c, 0, launch, PendingIntent.FLAG_IMMUTABLE);
        PendingIntent stop = PendingIntent.getService(c, 1, new Intent(c, SessionService.class).setAction(STOP), PendingIntent.FLAG_IMMUTABLE);
        return new Notification.Builder(c, CHANNEL)
            .setSmallIcon(c.getResources().getIdentifier("i_notification", "drawable", c.getPackageName()))
            .setContentTitle(text)
            .setContentIntent(open)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
            .addAction(new Notification.Action.Builder(null, "切断", stop).build())
            .build();
    }
    @Override public int onStartCommand(Intent intent, int flags, int id) {
        if (intent != null && STOP.equals(intent.getAction())) {
            end();
            return START_NOT_STICKY;
        }
        startForeground(ID, notification(this), ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE);
        running = true;
        if (!wanted) stopSelf();
        return START_NOT_STICKY;
    }
    // Swiped away from recent apps: the session ends with the window.
    @Override public void onTaskRemoved(Intent intent) {
        end();
    }
    private void end() {
        Main main = Main.active;
        if (main != null) main.disconnect();
        stopSelf();
    }
    @Override public void onDestroy() {
        running = false;
        super.onDestroy();
    }
    @Override public IBinder onBind(Intent intent) { return null; }
}
