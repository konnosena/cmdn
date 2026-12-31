package app.cmdn;

import android.graphics.*;
import android.text.*;
import android.view.*;
import android.view.inputmethod.*;
import android.widget.*;
import org.json.*;
import java.util.*;

/** The list of shared tabs and the terminal screen, laid out as the phone web app's. */
final class WorkspaceView {
    private static final Map<String,String> SHELLS = Map.of("cmd","cmd","powershell","PowerShell","wsl","WSL");
    private final Main a;
    private final Main.Session session;
    private final TerminalCanvas terminal;
    private final Map<String,String> drafts = new HashMap<>();
    private JSONObject state;
    private String selected, attached, requested, pendingFolder;
    private long pendingUntil;
    private final Set<String> known = new HashSet<>();
    private boolean ctrl, enter, keyboardShown;
    private TextView title, subtitle, ctrlKey;
    private ImageView shell, keyboard, enterButton;
    private LinearLayout activity, sendRow;
    private EditText input;
    private ScrollView list;
    private int folderScroll, sessionPosition, sessionTop;
    // The session view: offered when the PC lists its sessions, remembered between connections.
    private static final String VIEW_KEY = "list_view", RESUMING = "セッションを開いています…";
    private static final long POLL_MS = 30000, LOADING_DELAY = 300;
    private boolean sessionsSupported, sessionsAsked, loadingShown, started = true;
    private List<SessionList.Item> sessions; // null until the PC answers
    private SessionList sessionList;
    private String view, query = "", listKey, pendingSession;
    private long pendingSessionUntil;
    private final Runnable poll = this::poll;
    // cmdの幅: the PC lets the phone take a pane's width (state "width"); the claim waits for the attached pane and
    // its laid-out view; sizes settle for SIZE_MS before they go, so a rotation or the keyboard redraws once.
    private static final long SIZE_MS = 150;
    private boolean widthSupported, claimQueued, sizePending;
    private String sentSize;
    private final Runnable sendSize = this::sendSize;

    WorkspaceView(Main activity,Main.Session session){
        this.a=activity;
        this.session=session;
        terminal=new TerminalCanvas(a);
        terminal.sized=this::sized;
        terminal.keys=new TerminalCanvas.Keys(){
            // As the web's onInput: Ctrl on the key bar turns the next character into a control code.
            @Override public void text(String data){
                if(ctrl && data.length()==1){
                    String code=control(data.charAt(0));
                    if(code!=null)data=code;
                    setCtrl(false);
                }else if(bracketed(data))data="\033[200~"+data+"\033[201~";
                type(data);
            }
            @Override public void arrow(char direction,int modifier){
                if(modifier>1)key("\033[1;"+modifier+direction);
                else WorkspaceView.this.arrow(direction);
            }
            @Override public void closed(){direct(false);}
        };
        enter=a.options().getBoolean("enter",true);
        view=a.options().getString(VIEW_KEY,"folders");
        renderList();
    }
    private void send(String type,String... fields){
        try {
            JSONObject msg=new JSONObject().put("type",type);
            for(int i=0;i<fields.length;i+=2)msg.put(fields[i],fields[i+1]);
            session.send(msg);
        } catch(JSONException e){throw new IllegalArgumentException(e);}
    }
    void receive(byte[] data) throws JSONException {
        if(data[0]==1){
            if(attached!=null && attached.equals(selected))terminal.output(data);
            return;
        }
        if(data[0]!=0)return;
        JSONObject m=new JSONObject(new String(data,1,data.length-1,java.nio.charset.StandardCharsets.UTF_8));
        String id=m.optString("pane");
        switch(m.getString("type")){
            case "state":
                state=m.getJSONObject("state");
                sessionsSupported=m.optBoolean("sessions",false);
                widthSupported=m.optBoolean("width",false);
                refresh();
                break;
            case "sessions":
                sessions=SessionList.parse(m.optJSONArray("items"));
                showSessions();
                break;
            case "attached":
                attached=id;
                if(id.equals(selected)){
                    terminal.reset(m.getInt("cols"),m.getInt("rows"));
                    requested=null;
                    // Opening the pane takes its width. The PC attaching again after a hiccup does not.
                    if(claimQueued){sentSize=null;sendSize();}
                }
                break;
            case "size":
                if(id.equals(attached) && id.equals(selected))terminal.size(m.getInt("cols"),m.getInt("rows"));
                break;
            case "exit":
                if(id.equals(selected)){attached=requested=null;a.toast("プロセスが終了しました",false);}
                break;
            case "error":
                requested=pendingFolder=pendingSession=null;
                a.toast(m.optString("message","操作できませんでした"),true);
                break;
        }
    }

    private static final class Pane {
        final String id,shell,label,title,folder,path,activity,session;
        final boolean running,active;
        Pane(String id,String shell,String label,String title,String folder,String path,String activity,boolean running,boolean active,String session){
            this.id=id;this.shell=shell;this.label=label;this.title=title;this.folder=folder;this.path=path;
            this.activity=activity;this.running=running;this.active=active;this.session=session;
        }
    }
    // The session a pane resumes, while the PC marks it so.
    private static String session(JSONObject pane){
        JSONObject marker=pane.optJSONObject("session");
        if(marker==null)return null;
        String tool=marker.optString("tool"),id=marker.optString("id");
        return tool.isEmpty() || id.isEmpty()?null:tool+":"+id;
    }
    // Newest activity first, as the web app sorts; the sort is stable, so ties keep the PC's order.
    private JSONArray folders(){
        JSONArray w=state==null?null:state.optJSONArray("workspaces");
        List<JSONObject> sorted=new ArrayList<>();
        for(int i=0;w!=null && i<w.length();i++){
            JSONObject f=w.optJSONObject(i);
            if(f!=null)sorted.add(f);
        }
        sorted.sort((x,y)->Double.compare(y.optDouble("updatedAt",0),x.optDouble("updatedAt",0)));
        return new JSONArray(sorted);
    }
    // Names as the web app's: the tab's name or program title, else the shell; panes of a split tab are numbered.
    private static List<Pane> panes(JSONObject folder,JSONObject tab,int index)throws JSONException{
        List<Pane> result=new ArrayList<>();
        String name=tab.optString("name");
        if(name.isEmpty())name=tab.optString("title");
        String place=folder.optString("name");
        if(place.isEmpty())place=folder.getString("path");
        JSONArray panes=tab.optJSONArray("panes");
        for(int j=0;panes!=null && j<panes.length();j++){
            JSONObject p=panes.getJSONObject(j);
            String shell=p.optString("shell","cmd");
            String own=p.optString("label");
            if(own.isEmpty())own=SHELLS.getOrDefault(shell,"cmd");
            String base=name.isEmpty()?own:name;
            String numbered=own+" "+p.optInt("number",j+1);
            boolean split=panes.length()>1;
            result.add(new Pane(p.getString("id"),shell,split?numbered:base,split?base+" · "+numbered:base,
                place,folder.getString("path"),p.optString("activity"),p.optBoolean("running"),tab.optBoolean("active"),session(p)));
        }
        return result;
    }
    private List<Pane> allPanes()throws JSONException{
        List<Pane> result=new ArrayList<>();
        JSONArray folders=folders();
        for(int i=0;i<folders.length();i++){
            JSONObject f=folders.getJSONObject(i);
            JSONArray tabs=f.optJSONArray("tabs");
            for(int j=0;tabs!=null && j<tabs.length();j++)result.addAll(panes(f,tabs.getJSONObject(j),j));
        }
        return result;
    }
    private void refresh()throws JSONException{
        Pane current=null;
        long now=System.currentTimeMillis();
        if(pendingFolder!=null && now>pendingUntil)pendingFolder=null;
        if(pendingSession!=null && (now>pendingSessionUntil || selected!=null))pendingSession=null;
        for(Pane p:allPanes()){
            if(p.path.equals(pendingFolder) && !known.contains(p.id)){
                pendingFolder=null;open(p);return;
            }
            // The session's running pane, which the PC brought forward, or the one it is starting for it.
            if(pendingSession!=null && pendingSession.equals(p.session) && (p.running || !known.contains(p.id))){
                pendingSession=null;
                a.dismissToast(RESUMING);
                open(p,false);
                return;
            }
            if(p.id.equals(selected))current=p;
        }
        if(current!=null){
            title.setText(current.title);
            subtitle.setText(current.folder);
            shell.setImageDrawable(new Ui(a).icon(icon(current.shell),a.display.theme().shell(current.shell)));
            showActivity(current.activity);
            if(current.running && attached==null && requested==null)attach(current.id);
        }else if(selected!=null)showList();
        // The session view keeps its search box and place; only a change to its top bar rebuilds it.
        else if(!sessionView() || !listKey().equals(listKey))renderList();
    }
    // .term-activity: the icon without its label.
    private void showActivity(String state){
        if(activity==null)return;
        activity.removeAllViews();
        View badge=new Ui(a).activity(state,false);
        if(badge!=null)activity.addView(badge);
        activity.setVisibility(badge==null?View.GONE:View.VISIBLE);
    }
    private static String icon(String shell){return SHELLS.containsKey(shell)?shell:"cmd";}

    // .top-bar
    private LinearLayout topBar(Ui u){
        LinearLayout bar=u.row(6);
        bar.setMinimumHeight(u.dp(48));
        bar.setPadding(u.dp(6),0,u.dp(6),0);
        return bar;
    }
    private boolean canAdd(){
        JSONArray folders=folders();
        for(int i=0;i<folders.length();i++)if(folders.optJSONObject(i).optBoolean("canAdd",true))return true;
        return false;
    }
    private boolean sessionView(){return sessionsSupported && "sessions".equals(view);}
    private String listKey(){return sessionsSupported+":"+sessionView()+":"+canAdd();}
    private void saveListScroll(){
        if(list!=null)folderScroll=list.getScrollY();
        if(sessionList!=null){sessionPosition=sessionList.position();sessionTop=sessionList.top();}
    }
    private void setView(String next){
        if(next.equals(view))return;
        saveListScroll();
        view=next;
        a.options().edit().putString(VIEW_KEY,next).apply();
        renderList();
    }
    private void renderList(){
        Ui u=new Ui(a);
        saveListScroll();
        list=null;
        sessionList=null;
        listKey=listKey();
        int y=folderScroll;
        LinearLayout screen=u.column(0);
        LinearLayout bar=topBar(u);
        if(sessionsSupported){
            // .view-switch, at most 260 wide, at the start of the bar.
            FrameLayout slot=new FrameLayout(a);
            Ui.Column capped=new Ui.Column(a,u.dp(260));
            capped.addView(u.segmented(new String[]{"フォルダー","セッション"},sessionView()?1:0,14,36,i->setView(i==1?"sessions":"folders")));
            slot.addView(capped,new FrameLayout.LayoutParams(-1,-2,Gravity.START|Gravity.CENTER_VERTICAL));
            bar.addView(slot,Ui.margins(Ui.fill(),u.dp(2),0,0,0));
        }else{
            TextView heading=Ui.truncate(u.text("cmdn",17,u.t.text,650));
            heading.setPadding(u.dp(8),0,0,0);
            bar.addView(heading,Ui.fill());
        }
        bar.addView(u.iconButton("display","表示",44,false,a::showDisplay));
        if(canAdd())bar.addView(u.iconButton("plus","新しいタブ",44,false,this::newTab));
        screen.addView(bar);
        screen.addView(u.rule());
        if(sessionView()){
            sessionList=new SessionList(a,footer(u),query,sessionPosition,sessionTop,this::resume,q->query=q);
            screen.addView(sessionList.view,new LinearLayout.LayoutParams(-1,0,1));
            a.show(screen);
            showSessions();
            startPolling();
            return;
        }
        stopPolling();
        LinearLayout body=u.column(0);
        body.setPadding(0,0,0,u.dp(16));
        JSONArray folders=folders();
        try {
            for(int i=0;i<folders.length();i++){
                body.addView(folder(u,folders.getJSONObject(i)));
                body.addView(u.rule());
            }
        } catch(JSONException e){a.home("一覧を読み取れませんでした。");return;}
        if(state==null || folders.length()==0){
            TextView empty=u.text(state==null?"接続しています…":"PCのcmdnで開いているフォルダーはありません",15,u.t.secondary,400);
            empty.setGravity(Gravity.CENTER);
            empty.setPadding(u.dp(16),u.dp(24),u.dp(16),u.dp(24));
            body.addView(empty);
        }
        body.addView(footer(u));
        list=Ui.scroll(a);
        list.addView(body);
        screen.addView(list,new LinearLayout.LayoutParams(-1,0,1));
        a.show(screen);
        ScrollView target=list;
        target.post(()->target.scrollTo(0,y));
    }
    // The end of both views: 接続を切る and the version line.
    private View footer(Ui u){
        LinearLayout footer=u.column(0);
        footer.setPadding(0,0,0,u.dp(16));
        TextView leave=u.link("接続を切る",()->a.home("切断しました。"));
        LinearLayout.LayoutParams at=Ui.margins(Ui.lp(-2,-2),0,u.dp(28),0,0);
        at.gravity=Gravity.CENTER_HORIZONTAL;
        footer.addView(leave,at);
        TextView version=u.text(session.ip+" · cmdn Android "+version(),12,u.t.secondary,400);
        version.setGravity(Gravity.CENTER);
        version.setPadding(u.dp(12),u.dp(4),u.dp(12),0);
        footer.addView(version);
        return footer;
    }
    private void showSessions(){
        if(sessionList==null)return;
        if(sessions==null)sessionList.show(null,loadingShown?"読み込み中…":"");
        else sessionList.show(sessions,null);
    }
    // While the session view is on screen: now, then every 30 seconds.
    private void startPolling(){
        a.root.removeCallbacks(poll);
        if(started && sessionList!=null)poll();
    }
    private void stopPolling(){a.root.removeCallbacks(poll);}
    private void poll(){
        a.root.removeCallbacks(poll);
        if(!started || sessionList==null || a.current!=session)return;
        send("sessions");
        if(!sessionsAsked){
            sessionsAsked=true;
            a.root.postDelayed(()->{
                if(a.current!=session || sessions!=null)return;
                loadingShown=true;
                showSessions();
            },LOADING_DELAY);
        }
        a.root.postDelayed(poll,POLL_MS);
    }
    /** The window went to the background or came back. */
    void visible(boolean shown){
        started=shown;
        if(shown){
            startPolling();
            // Coming back to the pane takes its width again.
            if(selected!=null){claimQueued=true;sendSize();}
        }else{
            stopPolling();
            release();
        }
    }

    // --- cmdの幅 ---------------------------------------------------------------

    private boolean takesWidth(){return widthSupported && a.display.width==Display.PHONE;}
    /** The view's natural size may have changed: rotation, unfolding, the text size. */
    private void sized(){
        sizePending=true;
        a.root.removeCallbacks(sendSize);
        a.root.postDelayed(sendSize,SIZE_MS);
    }
    // The pane's PTY takes the phone's size: a queued claim takes the pane, otherwise a new size goes out, which the
    // PC applies only while this phone has the pane.
    private void sendSize(){
        a.root.removeCallbacks(sendSize);
        sizePending=false;
        if(!takesWidth() || !started || attached==null || !attached.equals(selected))return;
        int[] size=terminal.natural();
        if(size==null)return;
        String key=attached+":"+size[0]+"x"+size[1];
        String type;
        if(claimQueued){type="claim";claimQueued=false;}
        else if(key.equals(sentSize))return;
        else type="resize";
        sentSize=key;
        try{session.send(new JSONObject().put("type",type).put("pane",attached).put("cols",size[0]).put("rows",size[1]));}
        catch(JSONException e){throw new IllegalArgumentException(e);}
    }
    // In the background, or with PCのまま, the PC gets the width back.
    private void release(){
        a.root.removeCallbacks(sendSize);
        sizePending=false;
        if(takesWidth() && attached!=null)send("release","pane",attached);
    }
    /** cmdの幅 changed in the 表示 sheet. */
    void widthChanged(){
        if(a.display.width==Display.PC){
            claimQueued=false;
            if(widthSupported && attached!=null)send("release","pane",attached);
        }else if(selected!=null){
            claimQueued=true;
            sentSize=null;
            sendSize();
        }
    }
    // Tapping a session: the PC opens it, or brings its running tab forward, and this lands on that pane.
    private void resume(SessionList.Item item){
        try{session.send(new JSONObject().put("type","resume-session").put("tool",item.tool).put("id",item.id));}
        catch(JSONException e){return;}
        if(sessionList!=null)sessionList.blur();
        String key=item.key();
        try{
            List<Pane> panes=allPanes();
            for(Pane p:panes)if(key.equals(p.session) && p.running){open(p);return;}
            for(Pane p:panes)known.add(p.id);
        }catch(JSONException e){return;}
        pendingSession=key;
        pendingSessionUntil=System.currentTimeMillis()+20000;
        a.toast(RESUMING,false);
    }
    private String version(){
        try{return a.getPackageManager().getPackageInfo(a.getPackageName(),0).versionName;}
        catch(Exception e){return "";}
    }
    // .workspace: the folder, then its tabs.
    private View folder(Ui u,JSONObject f)throws JSONException{
        LinearLayout section=u.column(0);
        section.setPadding(0,u.dp(6),0,u.dp(10));
        LinearLayout head=u.row(10);
        head.setMinimumHeight(u.dp(44));
        head.setPadding(u.dp(16),u.dp(8),u.dp(16),u.dp(4));
        head.addView(u.icon("folder",u.t.secondary,20));
        LinearLayout text=u.column(0);
        String name=f.optString("name");
        text.addView(Ui.truncate(u.text(name.isEmpty()?f.getString("path"):name,15,u.t.text,600)));
        text.addView(Ui.truncate(u.text(f.getString("path"),12,u.t.secondary,400)));
        head.addView(text,Ui.fill());
        section.addView(head);
        JSONArray tabs=f.optJSONArray("tabs");
        for(int i=0;tabs!=null && i<tabs.length();i++){
            JSONObject tab=tabs.getJSONObject(i);
            List<Pane> panes=panes(f,tab,i);
            LinearLayout box=u.column(0);
            boolean split=panes.size()>1;
            if(split){
                String name2=tab.optString("name");
                if(name2.isEmpty())name2=tab.optString("title");
                TextView label=Ui.truncate(u.text(name2.isEmpty()?"タブ "+(i+1):name2,13,tab.optBoolean("active")?u.t.text:u.t.secondary,400));
                label.setPadding(u.dp(42),u.dp(8),u.dp(10),u.dp(2));
                box.addView(label);
            }
            for(Pane p:panes)box.addView(paneRow(u,p,split));
            section.addView(box,Ui.margins(Ui.lp(-1,-2),u.dp(8),u.dp(2),u.dp(8),u.dp(2)));
        }
        return section;
    }
    // .pane-row: opening a stopped pane starts it.
    private View paneRow(Ui u,Pane p,boolean nested){
        LinearLayout row=u.row(6);
        row.setMinimumHeight(u.dp(48));
        row.setPadding(u.dp(nested?42:14),0,0,0);
        row.setBackground(Ui.pressable(u.box(u.t.hover,0,8),null));
        LinearLayout open=u.row(10);
        open.addView(u.shell(p.shell,18));
        open.addView(Ui.truncate(u.text(p.label,15,u.t.text,p.active?600:400)),Ui.fill());
        View badge=u.activity(p.activity,true);
        if(badge!=null)open.addView(badge);
        open.setPadding(0,0,u.dp(10),0);
        row.addView(open,Ui.fill());
        if(!p.running){
            TextView start=u.control("起動",14,34,()->open(p));
            start.setPadding(u.dp(14),0,u.dp(14),0);
            row.addView(start,Ui.margins(Ui.lp(-2,-2),0,0,u.dp(8),0));
        }
        row.setContentDescription(p.label);
        Ui.click(row,()->open(p));
        return row;
    }

    // The new-tab sheet: a folder, then a shell.
    private void newTab(){
        Ui u=new Ui(a);
        List<JSONObject> choices=new ArrayList<>();
        JSONArray folders=folders();
        for(int i=0;i<folders.length();i++){
            JSONObject f=folders.optJSONObject(i);
            if(f!=null && f.optBoolean("canAdd",true))choices.add(f);
        }
        String active=state==null?"":state.optString("activeWorkspace");
        String[] chosen={choices.isEmpty()?null:choices.get(0).optString("path")};
        for(JSONObject f:choices)if(f.optString("path").equals(active))chosen[0]=active;
        LinearLayout body=u.column(0);
        LinearLayout radios=u.column(2);
        Runnable[] render={null};
        render[0]=()->{
            radios.removeAllViews();
            for(JSONObject f:choices){
                String path=f.optString("path"),name=f.optString("name");
                boolean on=path.equals(chosen[0]);
                LinearLayout choice=u.row(10);
                choice.setMinimumHeight(u.dp(52));
                choice.setPadding(u.dp(10),u.dp(4),u.dp(10),u.dp(4));
                choice.setBackground(u.box(on?u.t.checked:0,on?u.t.secondary:0,8));
                choice.addView(u.icon("folder",u.t.secondary,20));
                LinearLayout text=u.column(0);
                text.addView(Ui.truncate(u.text(name.isEmpty()?path:name,15,u.t.text,400)));
                text.addView(Ui.truncate(u.text(path,12,u.t.secondary,400)));
                choice.addView(text,Ui.fill());
                choice.setContentDescription(name.isEmpty()?path:name);
                Ui.click(choice,()->{chosen[0]=path;render[0].run();});
                radios.addView(choice);
            }
        };
        render[0].run();
        if(choices.isEmpty()){
            TextView empty=u.text("PCのcmdnでフォルダーを開いてください",15,u.t.secondary,400);
            empty.setGravity(Gravity.CENTER);
            empty.setPadding(u.dp(16),u.dp(24),u.dp(16),u.dp(24));
            body.addView(empty);
        }else{
            ScrollView scroll=Ui.scroll(a);
            scroll.addView(radios);
            body.addView(scroll,new LinearLayout.LayoutParams(-1,0,1));
        }
        LinearLayout shells=u.row(8);
        for(String shell:new String[]{"cmd","powershell","wsl"}){
            LinearLayout button=u.column(6);
            button.setGravity(Gravity.CENTER);
            button.setMinimumHeight(u.dp(64));
            button.setBackground(Ui.pressable(u.box(u.t.selection,u.t.controlBorder,10),u.box(u.t.control,u.t.controlBorder,10)));
            button.addView(u.shell(shell,22));
            button.addView(u.text(SHELLS.get(shell),14,u.t.text,400),Ui.lp(-2,-2));
            button.setEnabled(!choices.isEmpty());
            button.setAlpha(choices.isEmpty()?.4f:1);
            Ui.click(button,()->{
                if(chosen[0]==null)return;
                try{for(Pane p:allPanes())known.add(p.id);}catch(JSONException e){return;}
                pendingFolder=chosen[0];
                pendingUntil=System.currentTimeMillis()+20000;
                send("open-tab","workspace",chosen[0],"shell",shell);
                a.toast("タブを開いています…",false);
                a.closeSheet();
            });
            shells.addView(button,Ui.fill());
        }
        body.addView(shells,Ui.margins(Ui.lp(-1,-2),0,u.dp(12),0,0));
        a.sheet("new-tab","新しいタブ",false,body);
    }

    boolean showList(){
        if(selected==null)return false;
        if(input!=null){
            drafts.put(selected,input.getText().toString());
            a.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(input.getWindowToken(),0);
        }
        direct(false);
        // Leaving the pane gives its width back.
        send("detach");
        claimQueued=false;
        a.root.removeCallbacks(sendSize);
        selected=attached=requested=null;
        input=null;
        close();
        renderList();
        return true;
    }
    void close(){
        stopPolling();
        terminal.direct(false);
        terminal.clear();
        if(terminal.getParent() instanceof ViewGroup) ((ViewGroup)terminal.getParent()).removeView(terminal);
    }
    private void attach(String id){
        requested=id;
        send("attach","pane",id);
        a.root.postDelayed(()->{
            if(a.current==session && id.equals(requested) && id.equals(selected) && attached==null){
                requested=null;send("attach","pane",id);
            }
        },1200);
    }
    /** The 表示 sheet changed something; a new theme redraws the screen in its colours. */
    void displayChanged(boolean restyle){
        terminal.setDisplay(a.display);
        if(!restyle)return;
        if(selected==null){renderList();return;}
        try{
            for(Pane p:allPanes())if(p.id.equals(selected)){
                String text=input==null?null:input.getText().toString();
                int at=input==null?0:input.getSelectionStart();
                build(p);
                if(text!=null){input.setText(text);input.setSelection(Math.min(at,text.length()));}
                return;
            }
        }catch(JSONException ignored){}
        showList();
    }
    private void open(Pane p){open(p,true);}
    // A resumed session's pane is starting already, so landing on it does not start it.
    private void open(Pane p,boolean start){
        saveListScroll();
        list=null;
        sessionList=null;
        stopPolling();
        selected=p.id;
        attached=requested=null;
        ctrl=false;
        claimQueued=true;
        build(p);
        if(input!=null){input.setText(drafts.getOrDefault(selected,""));input.setSelection(input.length());}
        if(p.running)attach(p.id);
        else if(start)send("start","pane",p.id);
    }
    // The terminal screen: top bar, terminal, key bar and the input row.
    private void build(Pane p){
        Ui u=new Ui(a);
        LinearLayout screen=u.column(0);
        LinearLayout bar=topBar(u);
        bar.addView(u.iconButton("back","一覧に戻る",44,false,this::showList));
        shell=u.shell(p.shell,18);
        bar.addView(shell);
        LinearLayout heading=u.column(0);
        title=Ui.truncate(u.text(p.title,15,u.t.text,600));
        subtitle=Ui.truncate(u.text(p.folder,12,u.t.secondary,400));
        for(TextView v:new TextView[]{title,subtitle})v.setLineHeight(Math.round(v.getTextSize()*1.25f));
        heading.addView(title);
        heading.addView(subtitle);
        bar.addView(heading,Ui.fill());
        activity=u.row(0);
        activity.setPadding(u.dp(4),0,u.dp(4),0);
        bar.addView(activity);
        showActivity(p.activity);
        bar.addView(u.iconButton("display","表示",44,false,a::showDisplay));
        keyboard=keyboardButton(u);
        bar.addView(keyboard);
        screen.addView(bar);
        screen.addView(u.rule());
        if(terminal.getParent() instanceof ViewGroup) ((ViewGroup)terminal.getParent()).removeView(terminal);
        terminal.setDisplay(a.display);
        screen.addView(terminal,new LinearLayout.LayoutParams(-1,0,1));
        input=null;
        sendRow=null;
        controls(u,screen);
        if(sendRow!=null && terminal.direct())sendRow.setVisibility(View.GONE);
        a.show(screen);
    }
    // The web's キーボードで直接入力: the soft keyboard types into the terminal, and the text box steps aside.
    private ImageView keyboardButton(Ui u){
        return u.iconButton("keyboard","キーボードで直接入力",44,terminal.direct(),()->direct(!terminal.direct()));
    }
    private void direct(boolean on){
        if(sendRow==null || terminal.direct()==on)return;
        keyboardShown=false;
        if(on && input!=null){
            drafts.put(selected,input.getText().toString());
            input.clearFocus();
        }
        terminal.direct(on);
        sendRow.setVisibility(on?View.GONE:View.VISIBLE);
        ViewGroup bar=(ViewGroup)keyboard.getParent();
        int at=bar.indexOfChild(keyboard);
        bar.removeViewAt(at);
        keyboard=keyboardButton(new Ui(a));
        bar.addView(keyboard,at);
    }
    /** The soft keyboard opened or closed; closing it ends direct input. */
    void keyboard(boolean shown){
        terminal.keyboard(shown);
        if(!terminal.direct())return;
        if(shown)keyboardShown=true;
        else if(keyboardShown)direct(false);
    }
    private boolean bracketed(String data){
        return terminal.bracketedPaste && data.length()>1 && data.indexOf('\r')>=0;
    }
    private void type(String text){
        if(selected==null || !selected.equals(attached)){a.toast("タブの接続を待っています",false);return;}
        terminal.follow();
        // Typing takes the width, at the size the view has now.
        boolean claim=takesWidth();
        if(claim && sizePending)sendSize();
        try{session.send(new JSONObject().put("type","input").put("pane",selected).put("data",text).put("claim",claim));}
        catch(JSONException e){throw new IllegalArgumentException(e);}
    }
    private void key(String text){setCtrl(false);type(text);}
    private void arrow(char direction){
        if(ctrl){key("\033[1;5"+direction);return;}
        key((terminal.applicationCursor?"\033O":"\033[")+direction);
    }
    static String control(char c){
        if(c=='?')return "\177";
        int code=Character.toUpperCase(c);
        if(code==32)return "\0";
        if(code>=64 && code<=95)return String.valueOf((char)(code-64));
        return null;
    }
    private void setCtrl(boolean on){
        ctrl=on;
        if(ctrlKey==null)return;
        Ui u=new Ui(a);
        u.keyStyle(ctrlKey,on);
        if(input!=null)input.setHint(on?"Ctrl + 文字":"入力");
    }
    // The keyboard's Enter only types the text; the send button follows the Enter toggle.
    private void submit(boolean keyboard){
        String s=input.getText().toString();
        if(keyboard && s.isEmpty())return;
        if(attached==null){a.toast("タブの接続を待っています",false);return;}
        String code=ctrl && !s.isEmpty()?control(s.charAt(0)):null;
        if(code!=null)s=code+s.substring(1);
        else if(!keyboard && (enter || s.isEmpty()))s+="\r";
        type(s);
        setCtrl(false);
        input.setText("");
    }
    private void controls(Ui u,LinearLayout screen){
        screen.addView(u.rule());
        HorizontalScrollView strip=new HorizontalScrollView(a);
        strip.setHorizontalScrollBarEnabled(false);
        strip.setDefaultFocusHighlightEnabled(false);
        LinearLayout keys=u.row(5);
        keys.setPadding(u.dp(8),u.dp(6),u.dp(8),u.dp(6));
        strip.addView(keys);
        keys.addView(u.key("Esc","Esc",false,()->key("\033")));
        keys.addView(u.key("Tab","Tab",false,()->key("\t")));
        keys.addView(u.key("⇧Tab","Shift+Tab",false,()->key("\033[Z")));
        keys.addView(u.key("↑","上",false,()->arrow('A')));
        keys.addView(u.key("↓","下",false,()->arrow('B')));
        keys.addView(u.key("⏎","Enter",false,()->key("\r")));
        ctrlKey=u.key("Ctrl","Ctrl",ctrl,()->setCtrl(!ctrl));
        keys.addView(ctrlKey);
        keys.addView(u.key("^C","Ctrl+C",false,()->key("\003")));
        keys.addView(u.key("←","左",false,()->arrow('D')));
        keys.addView(u.key("→","右",false,()->arrow('C')));
        keys.addView(u.key("⌫","Backspace",false,()->key("\177")));
        screen.addView(strip);
        LinearLayout row=u.row(4);
        row.setGravity(Gravity.BOTTOM);
        row.setPadding(u.dp(6),u.dp(4),u.dp(6),u.dp(6));
        input=u.field(ctrl?"Ctrl + 文字":"入力",16,40,8);
        input.setPadding(u.dp(10),u.dp(8),u.dp(10),u.dp(8));
        input.setImeOptions(EditorInfo.IME_ACTION_SEND|EditorInfo.IME_FLAG_NO_EXTRACT_UI|EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING);
        input.setContentDescription("送信するテキスト");
        input.setOnEditorActionListener((v,id,event)->{
            if(event==null || event.getAction()==KeyEvent.ACTION_DOWN)submit(true);
            return true;
        });
        row.addView(input,Ui.fill());
        enterButton=enterButton(u);
        row.addView(enterButton);
        ImageView sendButton=u.icon("send",u.t.onText,40);
        int pad=u.dp(10);
        sendButton.setPadding(pad,pad,pad,pad);
        sendButton.setBackground(Ui.pressable(u.box(u.t.secondary,0,20),u.box(u.t.text,0,20)));
        sendButton.setContentDescription("送信");
        Ui.click(sendButton,()->submit(false));
        row.addView(sendButton);
        screen.addView(row);
        sendRow=row;
    }
    // .enter-toggle: pressed sends Enter after the text.
    private ImageView enterButton(Ui u){
        ImageView v=u.iconButton("enter","送信時にEnterを押す",40,enter,()->{
            enter=!enter;
            a.options().edit().putBoolean("enter",enter).apply();
            ViewGroup row=(ViewGroup)enterButton.getParent();
            int at=row.indexOfChild(enterButton);
            row.removeViewAt(at);
            enterButton=enterButton(new Ui(a));
            row.addView(enterButton,at);
        });
        v.setAlpha(enter?1:.55f);
        return v;
    }
}
