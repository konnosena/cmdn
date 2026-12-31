package app.cmdn;

import android.app.*;
import android.content.SharedPreferences;
import android.graphics.*;
import android.graphics.drawable.*;
import android.hardware.biometrics.*;
import android.net.*;
import android.os.*;
import android.security.keystore.*;
import android.system.ErrnoException;
import android.system.Os;
import android.system.OsConstants;
import android.text.InputType;
import android.util.Base64;
import android.view.*;
import android.view.inputmethod.InputMethodManager;
import android.widget.*;
import java.io.*;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.security.*;
import java.security.spec.ECGenParameterSpec;
import java.util.*;
import java.util.concurrent.*;
import java.util.concurrent.atomic.AtomicLong;
import javax.crypto.*;
import javax.crypto.spec.GCMParameterSpec;
import org.json.*;

public final class Main extends Activity {
    static { System.loadLibrary("cmdn_android"); }
    private static native byte[] noise(long id, int op, byte[] bytes) throws IOException;
    static final AtomicLong next = new AtomicLong();
    static final String SIGN = "cmdn.sign.v1", STORE = "cmdn.storage.v1";
    static final int AUTH = BiometricManager.Authenticators.BIOMETRIC_STRONG |
                            BiometricManager.Authenticators.DEVICE_CREDENTIAL;
    static final byte[] EMPTY = new byte[0];
    static byte[] bytes(String s) { return s.getBytes(StandardCharsets.UTF_8); }
    static String string(byte[] b) { return new String(b, StandardCharsets.UTF_8); }
    static String encode(byte[] b) { return Base64.encodeToString(b, Base64.NO_WRAP); }
    static byte[] decode(String s) { return Base64.decode(s, Base64.NO_WRAP); }
    static JSONArray array(byte[] data) {
        JSONArray a = new JSONArray();
        for (byte b : data) a.put(b & 255);
        return a;
    }
    static byte[] secret(JSONArray a) throws Exception {
        if (a.length() != 32) throw new IOException();
        byte[] b = new byte[32];
        for (int i=0;i<32;i++) b[i]=(byte)a.getInt(i);
        return b;
    }
    static InetAddress address(String ip) throws Exception {
        if (!ip.matches("[0-9]{1,3}(\\.[0-9]{1,3}){3}")) throw new IOException();
        InetAddress addr = InetAddress.getByName(ip);
        byte[] b = addr.getAddress();
        if (!addr.getHostAddress().equals(ip) || !(addr.isSiteLocalAddress() ||
            addr.isLinkLocalAddress() || b[0]==100 && (b[1]&192)==64)) throw new IOException();
        return addr;
    }
    static KeyStore keys() throws Exception {
        KeyStore ks = KeyStore.getInstance("AndroidKeyStore");
        ks.load(null);
        return ks;
    }
    static SecretKey storage() throws Exception {
        KeyStore ks = keys();
        if (ks.containsAlias(STORE)) return (SecretKey)ks.getKey(STORE,null);
        KeyGenerator gen = KeyGenerator.getInstance("AES","AndroidKeyStore");
        gen.init(new KeyGenParameterSpec.Builder(STORE, KeyProperties.PURPOSE_ENCRYPT | KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes("GCM").setEncryptionPaddings("NoPadding").setKeySize(256).build());
        return gen.generateKey();
    }
    static String seal(String text) throws Exception {
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(Cipher.ENCRYPT_MODE,storage());
        return encode(c.getIV())+"."+encode(c.doFinal(bytes(text)));
    }
    static JSONObject unseal(String text) throws Exception {
        String[] parts = text.split("\\.");
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        c.init(Cipher.DECRYPT_MODE,storage(),new GCMParameterSpec(128,decode(parts[0])));
        return new JSONObject(string(c.doFinal(decode(parts[1]))));
    }

    ScannerView scanner;
    // The window the notification's 切断 reaches.
    static Main active;
    static final int CAMERA_REQUEST = 10, NOTIFY_REQUEST = 11;
    void scan() {
        if (checkSelfPermission(android.Manifest.permission.CAMERA) != android.content.pm.PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{android.Manifest.permission.CAMERA}, CAMERA_REQUEST);
            return;
        }
        Ui u = ui();
        LinearLayout form = page("招待QRを読み取る","QR全体を枠の中央に合わせてください。",false);
        scanner = new ScannerView(this);
        FrameLayout frame = new FrameLayout(this);
        rounded(frame, u.dp(10));
        frame.setForeground(u.box(0, u.t.controlBorder, 10));
        frame.addView(scanner, -1, -1);
        int side = Math.min(Math.min(u.dp(340), root.getWidth()-u.dp(48)), root.getHeight()/2);
        form.addView(frame, -1, side);
        form.addView(u.link("キャンセル",()->home("")));
    }
    @Override public void onRequestPermissionsResult(int code,String[] permissions,int[] results) {
        super.onRequestPermissionsResult(code,permissions,results);
        if (code!=CAMERA_REQUEST || current!=null) return;
        if (results.length>0 && results[0]==android.content.pm.PackageManager.PERMISSION_GRANTED) scan();
        else home("読み取りにはカメラの許可が必要です。文字列の貼り付けでも接続できます。");
    }
    // Every invitation registers this phone with the PC.
    Session invitation(String value) throws Exception {
        if(!value.matches("cmdn2:[0-9.]+:[A-Za-z0-9_-]{43}")) throw new IOException();
        String[] p=value.split(":");
        address(p[1]);
        byte[] key=Base64.decode(p[2],Base64.URL_SAFE|Base64.NO_WRAP);
        if(key.length!=32)throw new IOException();
        return new Session(p[1],p[1],key,null,true);
    }
    void scanned(String value) {
        home("");
        try {
            Session s=invitation(value);
            confirm("端末を登録して接続","接続先  "+s.ip+"\nPCに表示されたアドレスと一致しますか？",
                "接続","キャンセル",()->start(s));
        } catch(Exception e) {home("cmdnの招待QRを読み取ってください。");}
    }

    FrameLayout root, overlay;
    volatile Session current;
    WorkspaceView workspace;
    Display display;
    int bottomInset;
    int dp(int n) { return Math.round(n*getResources().getDisplayMetrics().density); }
    Ui ui() { return new Ui(this); }
    SharedPreferences options() { return getSharedPreferences("options",0); }
    @Override public void onCreate(Bundle saved) {
        super.onCreate(saved);
        display = Display.load(options());
        active = this;
        Window window = getWindow();
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        // Draw behind the system bars on every version; the root's padding keeps content clear of them.
        window.setDecorFitsSystemWindows(false);
        window.setStatusBarColor(Color.TRANSPARENT);
        window.setNavigationBarColor(Color.TRANSPARENT);
        window.setNavigationBarContrastEnforced(false);
        root = new FrameLayout(this);
        root.setOnApplyWindowInsetsListener((v,insets)->{
            android.graphics.Insets i=insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.ime() | WindowInsets.Type.displayCutout());
            bottomInset=insets.getInsets(WindowInsets.Type.systemBars()).bottom;
            v.setPadding(i.left,i.top,i.right,i.bottom);
            if(workspace!=null)workspace.keyboard(insets.isVisible(WindowInsets.Type.ime()));
            return WindowInsets.CONSUMED;
        });
        setContentView(root);
        overlay = findViewById(android.R.id.content);
        applyTheme();
        if (Build.VERSION.SDK_INT>=33) getOnBackInvokedDispatcher().registerOnBackInvokedCallback(0,this::back);
        home("");
    }
    @Override public void onBackPressed(){back();}
    void back(){
        if(sheet!=null) closeSheet();
        else if(scanner!=null) home("");
        else if (workspace!=null && workspace.showList()) return;
        else if (current!=null) home("切断しました。");
        else finish();
    }
    @Override protected void onStart(){
        super.onStart();
        if(workspace!=null) workspace.visible(true);
    }
    // The session stays open in the background, kept alive by SessionService.
    @Override protected void onStop(){
        if(scanner!=null) home("");
        if(workspace!=null) workspace.visible(false);
        super.onStop();
    }
    @Override protected void onDestroy(){
        // A new window could not take this session over.
        Session previous=current;current=null;
        if(previous!=null){previous.close();SessionService.stop(this);}
        if(active==this) active=null;
        super.onDestroy();
    }
    /** The notification's 切断. */
    void disconnect(){
        if(current!=null) home("通知から切断しました。");
    }

    // The theme covers the whole app, the system bars included.
    void applyTheme(){
        Display.Theme t=display.theme();
        root.setBackgroundColor(t.background);
        getWindow().setBackgroundDrawable(new ColorDrawable(t.background));
        int light=WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS|WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
        WindowInsetsController bars=getWindow().getInsetsController();
        if(bars!=null) bars.setSystemBarsAppearance(t.light?light:0,light);
    }
    void show(View screen){
        closeSheet();
        root.removeAllViews();
        root.addView(screen);
    }
    static void rounded(View v,float radius){
        v.setOutlineProvider(new ViewOutlineProvider(){
            @Override public void getOutline(View view,Outline outline){outline.setRoundRect(0,0,view.getWidth(),view.getHeight(),radius);}
        });
        v.setClipToOutline(true);
    }
    // .pair-screen: the column of the pairing and lock screens. Returns its form.
    LinearLayout page(String heading,String hint,boolean logo){
        Ui u=ui();
        ScrollView scroll=Ui.scroll(this);
        scroll.setFillViewport(true);
        LinearLayout screen=u.column(0);
        screen.setGravity(Gravity.CENTER_HORIZONTAL);
        screen.setPadding(u.dp(24),u.dp(48),u.dp(24),u.dp(24));
        scroll.addView(screen,-1,-2);
        if(logo){
            ImageView icon=new ImageView(this);
            icon.setImageResource(getApplicationInfo().icon);
            rounded(icon,u.dp(14));
            screen.addView(icon,Ui.margins(Ui.lp(u.dp(64),u.dp(64)),0,0,0,u.dp(12)));
        }
        TextView title=u.text(heading,22,u.t.text,700);
        title.setGravity(Gravity.CENTER);
        title.setMaxWidth(u.dp(340));
        screen.addView(title);
        TextView detail=u.text(hint,14,u.t.secondary,400);
        detail.setGravity(Gravity.CENTER);
        detail.setMaxWidth(u.dp(320));
        screen.addView(detail,Ui.margins(Ui.lp(-2,-2),0,u.dp(8),0,u.dp(24)));
        Ui.Column form=new Ui.Column(this,u.dp(340));
        form.setDividerDrawable(Ui.spacer(u.dp(6)));
        form.setShowDividers(LinearLayout.SHOW_DIVIDER_MIDDLE);
        screen.addView(form,-1,-2);
        show(scroll);
        return form;
    }
    void home(String status){
        if(scanner!=null){scanner.stop();scanner=null;}
        Session previous=current;current=null;
        if(previous!=null) previous.close();
        SessionService.stop(this);
        if(workspace!=null){workspace.close();workspace=null;}
        Ui u=ui();
        LinearLayout form=page("cmdn","PCの「アプリから操作」で「端末を追加」を押してください。",true);
        if(!status.isEmpty()){
            TextView notice=u.text(status,14,u.t.warning,400);
            notice.setGravity(Gravity.CENTER);
            form.addView(notice,Ui.margins(Ui.lp(-1,-2),0,0,0,u.dp(8)));
        }
        if(UpdateProvider.available(this)>0){
            LinearLayout bar=u.row(10);
            bar.addView(u.text("新しいバージョンを取得しました。インストールの許可を求められた場合は、許可後にもう一度更新を押してください。",13,u.t.secondary,400),Ui.fill());
            bar.addView(u.control("cmdnを更新",13,30,()->UpdateProvider.install(this)));
            form.addView(bar,Ui.margins(Ui.lp(-1,-2),0,0,0,u.dp(8)));
        }
        Map<String,?> entries=getPreferences(0).getAll();
        if(!entries.isEmpty())form.addView(u.label("登録したPC"));
        for(String id:entries.keySet())form.addView(savedHost(u,id,entries.get(id)));
        form.addView(u.label(entries.isEmpty()?"招待":"新しいPC"));
        form.addView(u.primary("QRを読み取る",this::scan));
        EditText input=u.field("招待を貼り付け",16,46,8);
        input.setInputType(InputType.TYPE_CLASS_TEXT|InputType.TYPE_TEXT_VARIATION_PASSWORD);
        input.setTypeface(Typeface.DEFAULT);
        TextView error=u.error();
        form.addView(input);
        form.addView(error);
        form.addView(u.primary("招待で接続",()->{
            String s=input.getText().toString().trim();
            try {
                Session target=invitation(s);
                input.setText("");
                start(target);
            }catch(Exception e){fail(error,"招待の文字列を確認してください");}
        }));
        SharedPreferences prefs=options();
        form.addView(u.check("登録したPCから更新を自動取得",prefs.getBoolean("automatic",true),on->prefs.edit().putBoolean("automatic",on).apply()));
    }
    static void fail(TextView error,String message){error.setText(message);error.setVisibility(View.VISIBLE);}
    private View savedHost(Ui u,String id,Object value){
        LinearLayout card=u.column(6);
        card.setPadding(u.dp(12),u.dp(10),u.dp(12),0);
        card.setBackground(u.box(0,u.t.line,10));
        try {
            JSONObject host=unseal((String)value);
            String ip=host.getString("address");
            // The PC decides whether the registration has lapsed; this only shows the last connection.
            long used=host.optLong("last_used",0);
            card.addView(Ui.truncate(u.text(host.getString("name"),15,u.t.text,600)));
            if(used>0)card.addView(u.text("最終接続 "+new java.text.SimpleDateFormat("M/d HH:mm",Locale.JAPAN).format(new Date(used)),12,u.t.secondary,400));
            byte[] key=secret(host.getJSONArray("key"));
            EditText target=u.field("接続先のIPv4アドレス",16,46,8);
            target.setText(ip);
            TextView error=u.error();
            card.addView(target);
            card.addView(error);
            card.addView(u.primary("接続",()->{
                String address=target.getText().toString().trim();
                try{
                    address(address);
                    start(new Session(address,host.getString("name"),key,id,false));
                }catch(Exception e){fail(error,"LANかTailscaleのIPv4アドレスを入力してください");}
            }));
        }catch(Exception ignored){ card.addView(u.text("登録情報を読み込めません",15,u.t.text,400)); }
        card.addView(u.link("この登録を削除",()->confirm("この登録を削除","この端末から登録を削除しますか？","削除","戻る",()->{
            getPreferences(0).edit().remove(id).apply();home("PC側の登録はPCから解除してください。");
        })));
        return card;
    }
    void start(Session s){
        if(current!=null)return;
        if(getSystemService(BiometricManager.class).canAuthenticate(AUTH)!=BiometricManager.BIOMETRIC_SUCCESS){
            home("端末の画面ロックを設定してください。");return;
        }
        current=s;
        progress("接続しています",s.ip);
        // Started now, while in the foreground, which Android requires.
        SessionService.show(this,s.name+" に接続しています");
        new Thread(s,"cmdn-reader").start();
    }
    void progress(String heading,String note){
        Ui u=ui();
        LinearLayout form=page(heading,note,true);
        LinearLayout center=u.column(14);
        center.setGravity(Gravity.CENTER_HORIZONTAL);
        center.addView(u.spinner(24));
        center.addView(u.link("中止",()->home("")));
        form.addView(center);
    }

    // .sheet-backdrop and .sheet. A clear backdrop keeps the screen behind in view.
    View sheet;
    String sheetName;
    /** Caps the sheet at 85% of the window, as max-height does. */
    static final class Sheet extends LinearLayout {
        Sheet(android.content.Context c){super(c);setOrientation(VERTICAL);}
        @Override protected void onMeasure(int w,int h){
            super.onMeasure(w,MeasureSpec.makeMeasureSpec(MeasureSpec.getSize(h)*85/100,MeasureSpec.AT_MOST));
        }
    }
    void sheet(String name,String title,boolean clear,View content){
        closeSheet();
        Ui u=ui();
        FrameLayout backdrop=new FrameLayout(this);
        backdrop.setBackgroundColor(clear?0:u.t.backdrop);
        Ui.click(backdrop,this::closeSheet);
        Sheet panel=new Sheet(this);
        panel.setClickable(true);
        panel.setPadding(u.dp(12),u.dp(8),u.dp(12),u.dp(14)+bottomInset);
        GradientDrawable bg=u.box(u.t.sheet,u.t.sheetBorder,0);
        float r=u.dp(14);
        bg.setCornerRadii(new float[]{r,r,r,r,0,0,0,0});
        panel.setBackground(bg);
        if(clear){
            panel.setElevation(u.dp(16));
            panel.setOutlineAmbientShadowColor(u.t.shadow);
            panel.setOutlineSpotShadowColor(u.t.shadow);
        }
        LinearLayout head=u.row(0);
        head.setPadding(u.dp(6),u.dp(4),u.dp(4),u.dp(8));
        head.addView(u.text(title,16,u.t.text,700),Ui.fill());
        head.addView(u.iconButton("close","閉じる",44,false,this::closeSheet));
        panel.addView(head);
        panel.addView(content,new LinearLayout.LayoutParams(-1,0,1));
        // The bottom border sits just off screen, as the web's border-bottom: 0.
        FrameLayout.LayoutParams at=new FrameLayout.LayoutParams(-1,-2,Gravity.BOTTOM);
        at.bottomMargin=-u.dp(1);
        backdrop.addView(panel,at);
        overlay.addView(backdrop,-1,-1);
        sheet=backdrop;
        sheetName=name;
        if(toast!=null)toast.bringToFront();
    }
    void closeSheet(){
        if(sheet!=null)overlay.removeView(sheet);
        sheet=null;sheetName=null;
    }
    void confirm(String title,String message,String yes,String no,Runnable action){
        Ui u=ui();
        LinearLayout body=u.column(6);
        TextView text=u.text(message,15,u.t.text,400);
        text.setPadding(u.dp(6),0,u.dp(6),u.dp(10));
        body.addView(text);
        body.addView(u.primary(yes,()->{closeSheet();action.run();}));
        body.addView(u.link(no,this::closeSheet));
        sheet("confirm",title,false,body);
    }

    // .toast: in the app's own colours, above the sheets.
    TextView toast;
    void toast(String text,boolean error){
        Ui u=ui();
        if(toast!=null)overlay.removeView(toast);
        TextView v=u.text(text,14,error?u.t.error:u.t.text,400);
        v.setPadding(u.dp(14),u.dp(9),u.dp(14),u.dp(9));
        v.setBackground(u.box(u.t.toast,u.t.sheetBorder,8));
        v.setElevation(u.dp(6));
        v.setOutlineAmbientShadowColor(u.t.shadow);
        v.setOutlineSpotShadowColor(u.t.shadow);
        v.setMaxWidth(Math.max(u.dp(120),overlay.getWidth()-u.dp(32)));
        FrameLayout.LayoutParams at=new FrameLayout.LayoutParams(-2,-2,Gravity.BOTTOM|Gravity.CENTER_HORIZONTAL);
        at.bottomMargin=root.getPaddingBottom()+u.dp(110);
        overlay.addView(v,at);
        toast=v;
        v.postDelayed(()->{overlay.removeView(v);if(toast==v)toast=null;},3200);
    }

    void dismissToast(String text){
        if(toast==null || !toast.getText().toString().equals(text))return;
        overlay.removeView(toast);
        toast=null;
    }

    // The 表示 sheet. Each choice applies at once; the screen behind shows it.
    void showDisplay(){
        View focus=getCurrentFocus();
        if(focus!=null){
            getSystemService(InputMethodManager.class).hideSoftInputFromWindow(focus.getWindowToken(),0);
            focus.clearFocus();
        }
        Ui u=ui();
        LinearLayout settings=u.column(14);
        settings.setPadding(u.dp(4),0,u.dp(4),u.dp(4));
        LinearLayout sizes=u.segmented(Display.SIZE_LABELS,display.size,15,44,i->choose(i,-1,-1));
        for(int i=0;i<Display.SIZES.length;i++){
            TextView label=(TextView)sizes.getChildAt(i);
            label.setTextSize(Display.SIZES[i]);
            label.setLineHeight(Math.round(label.getTextSize()*1.2f));
        }
        settings.addView(group(u,"文字サイズ",sizes));
        settings.addView(group(u,"行間",u.segmented(Display.SPACING_LABELS,display.spacing,15,44,i->choose(-1,i,-1))));
        settings.addView(group(u,"cmdの幅",u.segmented(Display.WIDTH_LABELS,display.width,15,44,i->{
            if(i==display.width)return;
            display.width=i;
            display.save(options());
            if(workspace!=null)workspace.widthChanged();
            showDisplay();
        })));
        LinearLayout grid=u.column(8);
        for(int row=0;row<Display.THEMES.length;row+=2){
            LinearLayout line=u.row(8);
            for(int i=row;i<row+2;i++)line.addView(swatch(u,i),Ui.fill());
            grid.addView(line);
        }
        settings.addView(group(u,"テーマ",grid));
        ScrollView scroll=Ui.scroll(this);
        scroll.addView(settings);
        sheet("display","表示",true,scroll);
    }
    private View group(Ui u,String label,View options){
        LinearLayout group=u.column(0);
        TextView title=u.text(label,13,u.t.secondary,400);
        title.setPadding(u.dp(2),0,0,u.dp(6));
        group.addView(title);
        group.addView(options);
        return group;
    }
    // .theme-swatch: each theme in its own colours.
    private View swatch(Ui u,int index){
        Display.Theme theme=Display.THEMES[index];
        boolean on=index==display.theme;
        LinearLayout swatch=u.row(8);
        swatch.setMinimumHeight(u.dp(56));
        swatch.setPadding(u.dp(12),u.dp(8),u.dp(10),u.dp(8));
        GradientDrawable bg=u.box(theme.termBackground,u.t.controlBorder,10);
        if(on)bg.setStroke(u.dp(2),u.t.text);
        swatch.setBackground(bg);
        LinearLayout text=u.column(6);
        text.addView(Ui.truncate(u.text(theme.label,14,theme.foreground,600)));
        LinearLayout dots=u.row(4);
        for(int color:new int[]{1,3,2,6,4,5}){
            View dot=new View(this);
            dot.setBackground(u.box(theme.ansi[color],0,4));
            dots.addView(dot,u.dp(8),u.dp(8));
        }
        text.addView(dots);
        swatch.addView(text,Ui.fill());
        ImageView check=u.icon("check",theme.foreground,18);
        check.setVisibility(on?View.VISIBLE:View.INVISIBLE);
        swatch.addView(check);
        swatch.setContentDescription(theme.label);
        Ui.click(swatch,()->choose(-1,-1,index));
        return swatch;
    }
    private void choose(int size,int spacing,int theme){
        boolean restyle=theme>=0 && theme!=display.theme;
        if(size>=0)display.size=size;
        if(spacing>=0)display.spacing=spacing;
        if(theme>=0)display.theme=theme;
        display.save(options());
        if(restyle)applyTheme();
        if(workspace!=null)workspace.displayChanged(restyle);
        showDisplay();
    }
    /** A pinch picked another text size. */
    void pinched(int size){
        display.size=size;
        display.save(options());
        if(workspace!=null)workspace.displayChanged(false);
        if("display".equals(sheetName))showDisplay();
    }

    static final String ENDED="PCとの接続が終了しました。";
    static boolean timedOut(Throwable e){
        for(;e!=null;e=e.getCause())
            if(e instanceof ErrnoException && ((ErrnoException)e).errno==OsConstants.ETIMEDOUT) return true;
        return false;
    }
    // Connected: the notification says so, and Android 13 and later ask once whether it may show.
    void connected(Session s){
        SessionService.update(this,s.name+" に接続中");
        if(Build.VERSION.SDK_INT>=33 && !options().getBoolean("notify_asked",false)
            && checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS)!=android.content.pm.PackageManager.PERMISSION_GRANTED){
            options().edit().putBoolean("notify_asked",true).apply();
            requestPermissions(new String[]{android.Manifest.permission.POST_NOTIFICATIONS},NOTIFY_REQUEST);
        }
    }

    final class Session implements Runnable {
        final long id=next.incrementAndGet();
        final String ip,saved;
        String name;
        final byte[] key;
        final boolean enroll;
        final Socket socket=new Socket();
        final CancellationSignal cancel=new CancellationSignal();
        final CountDownLatch loaded=new CountDownLatch(1);
        final ExecutorService writer=new ThreadPoolExecutor(1,1,0,TimeUnit.SECONDS,new ArrayBlockingQueue<>(128));
        DataInputStream in;
        DataOutputStream out;
        ConnectivityManager.NetworkCallback network;
        Session(String ip,String name,byte[] key,String saved,boolean enroll){
            this.ip=ip;this.name=name;this.key=key;this.saved=saved;this.enroll=enroll;
        }
        void ui(Runnable task){runOnUiThread(()->{if(current==this)task.run();});}
        void close(){
            cancel.cancel();loaded.countDown();writer.shutdownNow();
            try{socket.close();}catch(IOException ignored){}
            if(network!=null){
                try{getSystemService(ConnectivityManager.class).unregisterNetworkCallback(network);}
                catch(IllegalArgumentException ignored){}
            }
        }
        // Linux's TCP_KEEPIDLE, TCP_KEEPINTVL and TCP_KEEPCNT: probes find a PC that went away
        // without counting as activity for its idle limit, as a message would.
        void keepAlive(){
            try(ParcelFileDescriptor fd=ParcelFileDescriptor.fromSocket(socket)){
                socket.setKeepAlive(true);
                Os.setsockoptInt(fd.getFileDescriptor(),OsConstants.IPPROTO_TCP,4,60);
                Os.setsockoptInt(fd.getFileDescriptor(),OsConstants.IPPROTO_TCP,5,20);
                Os.setsockoptInt(fd.getFileDescriptor(),OsConstants.IPPROTO_TCP,6,3);
            }catch(Exception ignored){}
        }
        // Without any network the session cannot go on; a switch to another one breaks the socket itself.
        void watchNetwork(){
            network=new ConnectivityManager.NetworkCallback(){
                @Override public void onLost(Network lost){ui(()->home("ネットワークが切れたため切断しました。"));}
            };
            getSystemService(ConnectivityManager.class).registerDefaultNetworkCallback(network);
        }
        void frame(byte[] data)throws IOException{
            out.writeShort(data.length);out.write(data);out.flush();
        }
        byte[] frame()throws IOException{
            byte[] b=new byte[in.readUnsignedShort()];in.readFully(b);return b;
        }
        void sendText(String s)throws IOException{
            byte[] data=bytes(s);
            if(data.length==0 || data.length>4194304)throw new IOException();
            for(int off=0;off<data.length;off+=61440){
                int n=Math.min(61440,data.length-off);
                byte[] chunk=new byte[n+1];
                chunk[0]=(byte)(off+n==data.length?1:0);
                System.arraycopy(data,off,chunk,1,n);
                frame(noise(id,2,chunk));
            }
        }
        byte[] read()throws IOException{
            ByteArrayOutputStream buf=new ByteArrayOutputStream();
            for(;;){
                byte[] part=noise(id,3,frame());
                if(part.length<2 || buf.size()+part.length-1>4194304)throw new IOException();
                buf.write(part,1,part.length-1);
                if(part[0]==1)return buf.toByteArray();
                if(part[0]!=0 || part.length!=61441)throw new IOException();
            }
        }
        void expect(String value)throws IOException{
            if(!string(read()).equals(value)) throw new IOException();
        }
        void prove(byte[] channel)throws Exception{
            KeyStore ks=keys();
            if(!ks.containsAlias(SIGN)){
                KeyPairGenerator gen=KeyPairGenerator.getInstance("EC","AndroidKeyStore");
                gen.initialize(new KeyGenParameterSpec.Builder(SIGN,KeyProperties.PURPOSE_SIGN)
                    .setAlgorithmParameterSpec(new ECGenParameterSpec("secp256r1"))
                    .setDigests(KeyProperties.DIGEST_SHA256)
                    .setUserAuthenticationRequired(true)
                    .setUserAuthenticationParameters(0,KeyProperties.AUTH_BIOMETRIC_STRONG|KeyProperties.AUTH_DEVICE_CREDENTIAL)
                    .build());
                gen.generateKeyPair();
            }
            byte[] encoded=ks.getCertificate(SIGN).getPublicKey().getEncoded();
            byte[] point=Arrays.copyOfRange(encoded,encoded.length-65,encoded.length);
            Signature sig=Signature.getInstance("SHA256withECDSA");
            sig.initSign((PrivateKey)ks.getKey(SIGN,null));
            CompletableFuture<Signature> result=new CompletableFuture<>();
            ui(()->{
                BiometricPrompt prompt=new BiometricPrompt.Builder(Main.this)
                    .setTitle("cmdn  ·  "+ip).setSubtitle("PCへの接続を許可しますか？")
                    .setAllowedAuthenticators(AUTH).build();
                prompt.authenticate(new BiometricPrompt.CryptoObject(sig),cancel,getMainExecutor(),new BiometricPrompt.AuthenticationCallback(){
                    @Override public void onAuthenticationSucceeded(BiometricPrompt.AuthenticationResult r){
                        result.complete(r.getCryptoObject().getSignature());
                    }
                    @Override public void onAuthenticationError(int code,CharSequence message){
                        result.completeExceptionally(new IOException());
                    }
                });
            });
            Signature signed=result.get(120,TimeUnit.SECONDS);
            signed.update(bytes("cmdn android proof v1"));signed.update(channel);
            long version=0;
            if ((saved!=null || enroll) && options().getBoolean("automatic",true)) {
                version=Math.max(getPackageManager().getPackageInfo(getPackageName(),0).getLongVersionCode(),UpdateProvider.available(Main.this));
            }
            // "width": this app takes the width of the pane it shows (0.6.1).
            sendText(new JSONObject().put("android_version",version).put("features",new JSONArray().put("width"))
                .put("android_key",array(point)).put("android_signature",array(signed.sign())).toString());
            expect("verified");
        }
        @Override public void run(){
            String failure="IPアドレス、招待期限、PCの待ち受けを確認してください。";
            try{
                socket.connect(new InetSocketAddress(address(ip),47824),8000);
                socket.setTcpNoDelay(true);socket.setSoTimeout(12000);
                in=new DataInputStream(socket.getInputStream());
                out=new DataOutputStream(socket.getOutputStream());
                if(saved!=null) out.write(bytes(saved));
                frame(noise(id,0,key));
                byte[] channel=noise(id,1,frame());
                sendText("ready");
                failure="端末の本人確認またはPCでの鍵の確認に失敗しました。";
                prove(channel);
                // The PC accepted the key and this phone: a successful connection, from this address.
                if(saved!=null){
                    String value=getPreferences(0).getString(saved,null);
                    if(value==null)throw new IOException();
                    JSONObject record=unseal(value).put("address",ip).put("last_used",System.currentTimeMillis());
                    getPreferences(0).edit().putString(saved,seal(record.toString())).apply();
                }
                if(enroll){
                    failure="登録できませんでした。新しい招待でやり直してください。";
                    socket.setSoTimeout(105000);
                    ui(()->progress("PCで承認してください","90秒以内にPCで「登録する」を押してください。"));
                    sendText(Build.MODEL);
                    JSONObject grant=new JSONObject(string(read())).put("address",ip).put("last_used",System.currentTimeMillis());
                    name=grant.optString("name",ip);
                    String selector=grant.getString("id");
                    if(!selector.matches("[A-Za-z0-9_-]{12}"))throw new IOException();
                    secret(grant.getJSONArray("key"));
                    String encrypted=seal(grant.toString());
                    if(!getPreferences(0).edit().putString(selector,encrypted).commit())throw new IOException();
                    sendText("stored");expect("registered");
                }
                socket.setSoTimeout(0);
                keepAlive();
                failure=ENDED;
                ui(()->{workspace=new WorkspaceView(Main.this,this);loaded.countDown();connected(this);});
                watchNetwork();
                if(!loaded.await(15,TimeUnit.SECONDS))throw new IOException();
                while(current==this){
                    byte[] data=read();
                    if(data[0]==2){
                        if((saved!=null || enroll) && options().getBoolean("automatic",true)){
                            try {
                                if(UpdateProvider.receive(Main.this,data))
                                    ui(()->toast("新しいcmdnを取得しました。切断後に更新できます。",false));
                            } catch(IOException ignored){}
                        }
                        continue;
                    }
                    CountDownLatch shown=new CountDownLatch(1);
                    runOnUiThread(()->{try{if(current==this)workspace.receive(data);}catch(Exception e){home("端末データを読み取れませんでした。");}finally{shown.countDown();}});
                    if(!shown.await(15,TimeUnit.SECONDS))throw new IOException();
                }
            }catch(Exception e){
                String message=failure.equals(ENDED) && timedOut(e)?"PCから応答がないため切断しました。":failure;
                ui(()->home(message));
            }finally{
                try{noise(id,4,EMPTY);}catch(IOException ignored){}
                try{socket.close();}catch(IOException ignored){}
            }
        }
        void send(JSONObject message) {
            if(current!=this)return;
            try {
                writer.execute(()->{
                    try { sendText(message.toString()); }
                    catch(IOException e){ ui(()->home("送信できませんでした。")); }
                });
            } catch(RejectedExecutionException e){ui(()->home("送信が混み合ったため切断しました。"));}
        }
    }
}
