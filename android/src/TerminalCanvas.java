package app.cmdn;

import android.content.Context;
import android.graphics.*;
import android.graphics.fonts.*;
import android.text.Editable;
import android.text.InputType;
import android.view.*;
import android.view.inputmethod.*;
import android.widget.OverScroller;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayDeque;
import java.util.HashMap;

/**
 * The PTY dimensions arrive from Windows: the phone's own while it has the pane's width, else the PC's,
 * wrapped at the phone's width. Gestures affect only our viewport.
 */
final class TerminalCanvas extends View {
    private static native byte[] screen(int op, int cols, int rows, int offset, byte[] data);
    // The web's touch scrolling (src/remote/term-view.js), in dp and ms: a fling this slow eases onto
    // its line over the last 1.5 dp; an ease from rest takes 150 ms.
    private static final float FLING_STOP = 0.02f, TAIL = 1.5f, SETTLE = 150;
    private static Typeface typeface;

    /** Where direct input goes. */
    interface Keys {
        void text(String data);
        void arrow(char direction, int modifier);
        void closed();
    }
    private interface Step { boolean step(float dt); }

    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG), ui = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Main owner;
    private final float density;
    private final GestureDetector gestures;
    private final ScaleGestureDetector pinch;
    private final OverScroller sideways;
    // Adjusted foregrounds by background, foreground and dimness; -1 when the colours already contrast.
    private final HashMap<Long,Integer> contrast = new HashMap<>();
    private final RectF pill = new RectF();
    private final ArrayDeque<float[]> samples = new ArrayDeque<>();
    private final Choreographer.FrameCallback tick = this::tick;
    private Display.Theme theme;
    private int font;
    private float spacing, line, cell, left, scale;
    // Pixels above the newest line, up to the oldest line found so far.
    private float pos, top = Float.MAX_VALUE;
    private int gridWidth, pinchFrom;
    private boolean pillShown;
    // The view's size without the soft keyboard: the natural rows count this height.
    private int fullWidth, fullHeight;
    private boolean keyboard;
    /** Called when the natural size may have changed. */
    Runnable sized;
    boolean applicationCursor, bracketedPaste;
    // Touch scrolling as the web's: the drag, the fling it caught, and the running glide or ease.
    private float startX, startY, lastX, lastY, caught, flingV;
    private Boolean vertical;
    private boolean tapStop;
    private long down;
    private VelocityTracker velocity;
    private Step motion;
    private long motionPrev;
    // Direct input: as xterm, the cursor shows once focused; the IME's composing text sits at it.
    Keys keys;
    private boolean direct, focused;
    private String composing = "";

    TerminalCanvas(Main owner) {
        super(owner);
        this.owner = owner;
        density = getResources().getDisplayMetrics().density;
        paint.setTypeface(typeface(owner));
        ui.setTypeface(Typeface.DEFAULT);
        setDisplay(owner.display);
        sideways = new OverScroller(owner);
        // A pinch steps through the four text sizes of the 表示 sheet, and saves the one it ends on.
        pinch = new ScaleGestureDetector(owner,new ScaleGestureDetector.SimpleOnScaleGestureListener(){
            @Override public boolean onScaleBegin(ScaleGestureDetector detector){
                pinchFrom=owner.display.size;scale=1;
                return true;
            }
            @Override public boolean onScale(ScaleGestureDetector detector){
                scale*=detector.getScaleFactor();
                int size=Display.nearest(Display.SIZES[pinchFrom]*scale);
                if(size!=owner.display.size)owner.pinched(size);
                return true;
            }
        });
        gestures = new GestureDetector(owner,new GestureDetector.SimpleOnGestureListener(){
            @Override public boolean onSingleTapUp(MotionEvent e){
                if(!tapStop && pillShown && pill.contains(e.getX(),e.getY()))latest();
                return true;
            }
            @Override public boolean onDoubleTap(MotionEvent e){latest();return true;}
        });
    }
    // The monospace font, then the web app's symbol font (src/remote/fonts, as TTF) for what it lacks.
    private static Typeface typeface(Context context){
        if(typeface!=null)return typeface;
        try{
            FontFamily symbols=new FontFamily.Builder(new Font.Builder(context.getAssets(),"symbols.ttf").build()).build();
            Font mono=null;
            for(Font f:SystemFonts.getAvailableFonts())
                if(f.getFile()!=null && f.getFile().getName().startsWith("DroidSansMono")){mono=f;break;}
            Typeface.CustomFallbackBuilder builder=mono==null?new Typeface.CustomFallbackBuilder(symbols)
                :new Typeface.CustomFallbackBuilder(new FontFamily.Builder(new Font.Builder(mono.getFile()).build()).build()).addCustomFallback(symbols);
            typeface=builder.setSystemFallback("monospace").build();
        }catch(Exception e){typeface=Typeface.MONOSPACE;}
        return typeface;
    }
    void setDisplay(Display display){
        if(theme!=display.theme())contrast.clear();
        boolean resized=font!=display.font() || spacing!=display.lineHeight();
        theme=display.theme();
        font=display.font();
        spacing=display.lineHeight();
        setBackgroundColor(theme.termBackground);
        invalidate();
        if(resized && sized!=null)sized.run();
    }
    void reset(int cols,int rows){
        screen(1,cols,rows,0,null);
        latest();
    }
    void size(int cols,int rows){screen(2,cols,rows,0,null); invalidate();}
    // Read back, the held copy stays as it is.
    void output(byte[] packet){screen(3,0,0,0,packet);if(pos==0)postInvalidateOnAnimation();}
    void clear(){screen(0,0,0,0,null);latest();}
    void latest(){sideways.forceFinished(true);left=0;follow();}
    /** Typing returns to the newest line, as xterm does. */
    void follow(){stopMotion();pos=0;top=Float.MAX_VALUE;invalidate();}
    private float pad(){return 4*density;}

    // --- natural size ------------------------------------------------------

    // xterm's cell: the width of "M"; the row is the font's height rounded up, times the line spacing, rounded down.
    private float cellWidth(){paint.setTextSize(font*density);return paint.measureText("M");}
    private float rowHeight(){
        paint.setTextSize(font*density);
        Paint.FontMetrics m=paint.getFontMetrics();
        return (float)Math.floor(Math.ceil(m.descent-m.ascent)*spacing);
    }
    /**
     * The columns and rows this view holds at the chosen text size, as the PTY gets them while the phone has the
     * pane's width. The rows count the height without the soft keyboard: a program redraws on every resize, and the
     * keyboard comes and goes all the time. While it is up, the newest lines stay in view above it.
     */
    int[] natural(){
        float pad=pad(),cell=cellWidth(),row=rowHeight();
        if(fullWidth<=0 || cell<=0 || row<=0)return null;
        return new int[]{Math.max(20,(int)((fullWidth-2*pad)/cell)),Math.max(5,(int)((fullHeight-2*pad)/row))};
    }
    /** The soft keyboard opened or closed. Called before the layout it causes. */
    void keyboard(boolean shown){keyboard=shown;}
    @Override protected void onSizeChanged(int w,int h,int oldW,int oldH){
        super.onSizeChanged(w,h,oldW,oldH);
        if(keyboard && w==fullWidth)fullHeight=Math.max(fullHeight,h);
        else{fullWidth=w;fullHeight=h;}
        if(sized!=null)sized.run();
    }
    private int maxLeft(){return Math.max(0,(int)Math.ceil(gridWidth*cell+2*pad())-getWidth());}

    // --- scrolling ---------------------------------------------------------

    private void scrollTo(float px){
        pos=Math.max(0,Math.min(top,px));
        invalidate();
    }
    private void tick(long nanos){
        if(motion==null)return;
        long now=nanos/1000000;
        float dt=Math.min(50,Math.max(0,now-motionPrev));
        motionPrev=now;
        if(!isAttachedToWindow()){stopMotion();return;}
        Step step=motion;
        if(!step.step(dt)){if(motion==step)stopMotion();return;}
        Choreographer.getInstance().postFrameCallback(tick);
    }
    // Runs step(dt) once a frame until it returns false; touch and frame times share the uptime clock.
    private void animate(long from,Step step){
        stopMotion();
        motion=step;
        motionPrev=from;
        Choreographer.getInstance().postFrameCallback(tick);
    }
    private void stopMotion(){
        if(motion!=null)Choreographer.getInstance().removeFrameCallback(tick);
        motion=null;
        flingV=0;
    }
    // An ease-out step over distance px: from speed v (px/ms), so a fling's tail has no jolt, or from rest.
    private Step ease(float distance,float v){
        float duration=v*distance>0?Math.min(1000,2*distance/v):SETTLE;
        return new Step(){
            float t,done;
            @Override public boolean step(float dt){
                t=Math.min(duration,t+dt);
                float rest=1-t/duration,part=1-rest*rest;
                scrollTo(pos+(part-done)*distance);
                done=part;
                if(t<duration)return true;
                scrollTo(Math.round(pos/line)*line);
                return false;
            }
        };
    }
    private void settle(long from){
        float distance=Math.round(pos/line)*line-pos;
        if(distance!=0)animate(from,ease(distance,0));
    }
    private void fling(float start,long from){
        float stop=FLING_STOP*density,tail=TAIL*density,sign=Math.signum(start);
        // Aim the decay so that its tail ends on a line; this changes v by at most half a line per 500 ms.
        float land=Math.round((pos+sign*((Math.abs(start)-stop)*500+tail))/line)*line;
        float aimed=land>=0 && land<=top?sign*((Math.abs(land-pos)-tail)/500+stop):start;
        animate(from,new Step(){
            float v=aimed;
            Step end;
            @Override public boolean step(float dt){
                if(end!=null)return end.step(dt);
                float decay=(float)Math.exp(-dt/500);
                scrollTo(pos+v*500*(1-decay)); // the decay's exact distance over dt
                v*=decay; // iOS deceleration 0.998/ms: -1/ln(0.998) is about 500 ms
                if(v<0?pos<=0:pos>=top)return false;
                if(Math.abs(v)<stop){
                    // Finish on the next line ahead, carrying on at the fling's own speed.
                    float next=(float)(v>0?Math.ceil(pos/line):Math.floor(pos/line))*line;
                    end=ease(next-pos,v);
                    v=0;
                }
                flingV=v;
                return true;
            }
        });
        flingV=aimed;
    }
    @Override public boolean onTouchEvent(MotionEvent e){
        pinch.onTouchEvent(e);
        gestures.onTouchEvent(e);
        if(velocity==null)velocity=VelocityTracker.obtain();
        velocity.addMovement(e);
        switch(e.getActionMasked()){
            case MotionEvent.ACTION_DOWN:
                down=e.getEventTime();
                caught=flingV;
                // A caught glide stays where it is, even between two lines.
                tapStop=motion!=null || !sideways.isFinished();
                stopMotion();
                sideways.forceFinished(true);
                startX=lastX=e.getX();
                startY=lastY=e.getY();
                vertical=null;
                samples.clear();
                break;
            case MotionEvent.ACTION_POINTER_DOWN:
                // A second finger stops a glide; a drag carries on once it lifts.
                stopMotion();
                if(vertical!=Boolean.TRUE)settle(e.getEventTime());
                caught=0;
                tapStop=false;
                samples.clear();
                break;
            case MotionEvent.ACTION_POINTER_UP:{
                int rest=e.getActionIndex()==0?1:0;
                lastX=e.getX(rest);
                lastY=e.getY(rest);
                samples.clear();
                break;
            }
            case MotionEvent.ACTION_MOVE:{
                if(e.getPointerCount()!=1 || pinch.isInProgress())break;
                float x=e.getX(),y=e.getY(),slop=6*density;
                if(vertical==null){
                    if(Math.abs(y-startY)<slop && Math.abs(x-startX)<slop)break;
                    vertical=Math.abs(y-startY)>Math.abs(x-startX);
                    getParent().requestDisallowInterceptTouchEvent(true);
                }
                if(vertical){
                    // Times from the touch's start, which a float holds exactly.
                    for(int i=0;i<e.getHistorySize();i++)samples.add(new float[]{e.getHistoricalEventTime(i)-down,e.getHistoricalY(i)});
                    float now=e.getEventTime()-down;
                    samples.add(new float[]{now,y});
                    while(samples.peekFirst()[0]<now-100)samples.pollFirst();
                    scrollTo(pos+y-lastY);
                }else{
                    left=Math.max(0,Math.min(maxLeft(),left+lastX-x));
                    invalidate();
                }
                lastX=x;
                lastY=y;
                break;
            }
            case MotionEvent.ACTION_UP:
            case MotionEvent.ACTION_CANCEL:{
                boolean cancelled=e.getActionMasked()==MotionEvent.ACTION_CANCEL;
                float v=0;
                if(vertical==Boolean.TRUE && !cancelled && samples.size()>1){
                    float[] first=samples.peekFirst(),last=samples.peekLast();
                    // A finger held still before lifting does not fling.
                    if(e.getEventTime()-down-last[0]<=50 && last[0]>first[0])v=(last[1]-first[1])/(last[0]-first[0]);
                    if(Math.abs(v)<0.1f*density)v=0;
                    else if(v*caught>0)v+=caught; // repeated flicks in one direction speed up
                }else if(vertical==Boolean.FALSE && !cancelled){
                    velocity.computeCurrentVelocity(1000);
                    sideways.fling((int)left,0,(int)-velocity.getXVelocity(),0,0,maxLeft(),0,0);
                    postInvalidateOnAnimation();
                }
                // Whatever ends the touch, the screen comes to rest on a whole line.
                if(v!=0)fling(v,e.getEventTime());
                else if(motion==null)settle(e.getEventTime());
                vertical=null;
                caught=0;
                samples.clear();
                velocity.recycle();
                velocity=null;
                break;
            }
        }
        return true;
    }
    @Override public boolean onGenericMotionEvent(MotionEvent e){
        if(e.getAction()==MotionEvent.ACTION_SCROLL){
            stopMotion();
            scrollTo(Math.round((pos+e.getAxisValue(MotionEvent.AXIS_VSCROLL)*line*3)/line)*line);
            return true;
        }
        return super.onGenericMotionEvent(e);
    }
    @Override public void computeScroll(){
        if(sideways.computeScrollOffset()){
            left=sideways.getCurrX();
            postInvalidateOnAnimation();
        }
    }
    @Override protected void onDetachedFromWindow(){
        stopMotion();
        super.onDetachedFromWindow();
    }

    // --- direct input --------------------------------------------------------

    /** The soft keyboard types into the terminal, as the web's キーボードで直接入力. */
    void direct(boolean on){
        if(direct==on)return;
        direct=on;
        composing="";
        InputMethodManager imm=owner.getSystemService(InputMethodManager.class);
        if(on){
            focused=true;
            setFocusable(true);
            setFocusableInTouchMode(true);
            requestFocus();
            imm.restartInput(this);
            WindowInsetsController insets=getWindowInsetsController();
            if(insets!=null)insets.show(WindowInsets.Type.ime());
        }else{
            imm.hideSoftInputFromWindow(getWindowToken(),0);
            imm.restartInput(this);
        }
        invalidate();
    }
    boolean direct(){return direct;}
    @Override protected void onFocusChanged(boolean gained,int direction,Rect previous){
        super.onFocusChanged(gained,direction,previous);
        if(!gained && direct && keys!=null)keys.closed();
    }
    @Override public boolean onCheckIsTextEditor(){return direct;}
    @Override public InputConnection onCreateInputConnection(EditorInfo out){
        if(!direct)return null;
        // Text without suggestions: Japanese still composes, while English arrives as it is typed.
        out.inputType=InputType.TYPE_CLASS_TEXT|InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS;
        out.imeOptions=EditorInfo.IME_ACTION_NONE|EditorInfo.IME_FLAG_NO_ENTER_ACTION|EditorInfo.IME_FLAG_NO_FULLSCREEN
            |EditorInfo.IME_FLAG_NO_EXTRACT_UI|EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING;
        out.initialSelStart=out.initialSelEnd=0;
        return new BaseInputConnection(this,true){
            // The editor holds only the text being composed; whatever is committed goes to the PC.
            private void flush(){
                Editable text=getEditable();
                String s=text.toString();
                text.clear();
                composed("");
                if(!s.isEmpty())typed(s);
            }
            @Override public boolean setComposingText(CharSequence text,int cursor){
                super.setComposingText(text,cursor);
                composed(getEditable().toString());
                return true;
            }
            @Override public boolean commitText(CharSequence text,int cursor){
                super.commitText(text,cursor);
                flush();
                return true;
            }
            @Override public boolean finishComposingText(){
                super.finishComposingText();
                flush();
                return true;
            }
            // Samsung Keyboard deletes several characters at once with its spell checking on.
            @Override public boolean deleteSurroundingText(int before,int after){
                if(getEditable().length()==0){
                    for(int i=0;i<before;i++)typed("\177");
                    return true;
                }
                return super.deleteSurroundingText(before,after);
            }
            @Override public boolean deleteSurroundingTextInCodePoints(int before,int after){
                return deleteSurroundingText(before,after);
            }
            @Override public boolean performEditorAction(int action){
                typed("\r");
                return true;
            }
        };
    }
    private void composed(String text){
        if(text.equals(composing))return;
        composing=text;
        if(!text.isEmpty())follow();
        invalidate();
    }
    private void typed(String text){
        if(keys!=null)keys.text(text.replace("\r\n","\r").replace('\n','\r'));
    }
    // Hardware keys and the soft keyboard's own key events, as xterm encodes them.
    @Override public boolean onKeyDown(int code,KeyEvent event){
        if(!direct || keys==null)return super.onKeyDown(code,event);
        boolean ctrl=event.isCtrlPressed(),alt=event.isAltPressed(),shift=event.isShiftPressed();
        int modifier=1+(shift?1:0)+(alt?2:0)+(ctrl?4:0);
        String app=applicationCursor?"\033O":"\033[";
        String data=null;
        switch(code){
            case KeyEvent.KEYCODE_DPAD_UP: keys.arrow('A',modifier);return true;
            case KeyEvent.KEYCODE_DPAD_DOWN: keys.arrow('B',modifier);return true;
            case KeyEvent.KEYCODE_DPAD_RIGHT: keys.arrow('C',modifier);return true;
            case KeyEvent.KEYCODE_DPAD_LEFT: keys.arrow('D',modifier);return true;
            case KeyEvent.KEYCODE_DEL: data=alt?"\033\177":"\177";break;
            case KeyEvent.KEYCODE_FORWARD_DEL: data="\033[3~";break;
            case KeyEvent.KEYCODE_ENTER: case KeyEvent.KEYCODE_NUMPAD_ENTER: data=alt?"\033\r":"\r";break;
            case KeyEvent.KEYCODE_TAB: data=shift?"\033[Z":"\t";break;
            case KeyEvent.KEYCODE_ESCAPE: data="\033";break;
            case KeyEvent.KEYCODE_MOVE_HOME: data=modifier>1?"\033[1;"+modifier+"H":app+"H";break;
            case KeyEvent.KEYCODE_MOVE_END: data=modifier>1?"\033[1;"+modifier+"F":app+"F";break;
            case KeyEvent.KEYCODE_PAGE_UP: data="\033[5~";break;
            case KeyEvent.KEYCODE_PAGE_DOWN: data="\033[6~";break;
            case KeyEvent.KEYCODE_INSERT: data="\033[2~";break;
            case KeyEvent.KEYCODE_F1: data="\033OP";break;
            case KeyEvent.KEYCODE_F2: data="\033OQ";break;
            case KeyEvent.KEYCODE_F3: data="\033OR";break;
            case KeyEvent.KEYCODE_F4: data="\033OS";break;
            case KeyEvent.KEYCODE_F5: data="\033[15~";break;
            case KeyEvent.KEYCODE_F6: data="\033[17~";break;
            case KeyEvent.KEYCODE_F7: data="\033[18~";break;
            case KeyEvent.KEYCODE_F8: data="\033[19~";break;
            case KeyEvent.KEYCODE_F9: data="\033[20~";break;
            case KeyEvent.KEYCODE_F10: data="\033[21~";break;
            case KeyEvent.KEYCODE_F11: data="\033[23~";break;
            case KeyEvent.KEYCODE_F12: data="\033[24~";break;
            default:{
                int c=event.getUnicodeChar(event.getMetaState()&~(KeyEvent.META_CTRL_MASK|KeyEvent.META_ALT_MASK));
                if(c==0 || (c&KeyCharacterMap.COMBINING_ACCENT)!=0)return super.onKeyDown(code,event);
                data=new String(Character.toChars(c));
                if(ctrl){
                    String control=WorkspaceView.control(data.charAt(0));
                    if(control!=null)data=control;
                }
                if(alt)data="\033"+data;
            }
        }
        typed(data);
        return true;
    }

    // --- drawing ---------------------------------------------------------------

    // Indexed and true colours as xterm.js 6 draws them; the theme supplies 0-15 and the defaults.
    private int resolve(int value){
        if(value>>>24==0)return value;
        int n=value&255;
        if(n<16)return theme.ansi[n]&0xffffff;
        if(n>=232)return (8+10*(n-232))*0x010101;
        n-=16;
        int[] steps={0,0x5f,0x87,0xaf,0xd7,0xff};
        return steps[n/36]<<16|steps[n/6%6]<<8|steps[n%6];
    }
    private int adjusted(int bg,int fg,boolean dim){
        long key=(long)bg<<25|(long)fg<<1|(dim?1:0);
        Integer cached=contrast.get(key);
        if(cached==null){
            // Dim text needs only half the ratio, or it could not look dim.
            cached=Display.ensureContrast(bg,fg,theme.contrast/(dim?2:1));
            contrast.put(key,cached);
        }
        return cached;
    }
    @Override protected void onDraw(Canvas canvas){
        float pad=pad();
        paint.setFakeBoldText(false);
        paint.setTextSkewX(0);
        paint.setUnderlineText(false);
        paint.setTextSize(font*density);
        cell=paint.measureText("M");
        // xterm's rows: the font's height rounded up, times the line spacing, rounded down; text centred in the row.
        Paint.FontMetrics m=paint.getFontMetrics();
        float height=(float)Math.ceil(m.descent-m.ascent);
        float lineHeight=(float)Math.floor(height*spacing);
        if(line>0 && lineHeight!=line){
            // Another size moves every line: stay on the same one.
            stopMotion();
            pos=Math.round(pos/line)*lineHeight;
            top=Float.MAX_VALUE;
        }
        line=lineHeight;
        float baseline=(line-(m.descent-m.ascent))/2-m.ascent;
        int cols=Math.max(2,(int)((getWidth()-2*pad)/cell));
        int rows=Math.max(1,(int)((getHeight()-2*pad)/line));
        // Lines from two below the view to two above it, placed by how far they sit above the newest one.
        byte[] frame=null;
        int skipped=0,count=0;
        pillShown=false;
        for(int attempt=0;attempt<2;attempt++){
            int requested=Math.max(0,(int)(pos/line)-2),wanted=rows+4;
            frame=screen(pos>0?5:4,cols,wanted,requested,null);
            if(frame==null)return;
            ByteBuffer scan=ByteBuffer.wrap(frame);
            skipped=scan.getInt();
            scan.position(12);
            count=0;
            while(scan.hasRemaining()){scan.position(scan.position()+4+scan.getInt(scan.position()));count++;}
            // Fewer lines than asked for: this reached the oldest one.
            top=skipped<requested || count<wanted?Math.max(0,skipped+count-rows)*line:Float.MAX_VALUE;
            if(pos<=top)break;
            pos=top;
        }
        ByteBuffer buf=ByteBuffer.wrap(frame);
        buf.getInt();
        gridWidth=buf.getInt();
        int flags=buf.getInt();
        applicationCursor=(flags&1)!=0;
        bracketedPaste=(flags&8)!=0;
        // As xterm: the cursor appears once focused or after a buffer switch, and fills while focused.
        boolean cursor=(flags&2)==0 && (focused || (flags&4)!=0),block=cursor && direct;
        left=Math.min(maxLeft(),left);
        int background=theme.termBackground&0xffffff, foreground=theme.foreground&0xffffff;
        // A screen that is not full yet starts at the top.
        float y=top==0 && skipped+count<rows?pad:pad+(rows-skipped-count)*line+pos;
        float caretX=0,caretY=-1;
        // Whole rows at rest, as xterm's viewport; a scroll shows the rest of a line only in between.
        canvas.save();
        canvas.clipRect(0,pad,getWidth(),pad+rows*line);
        while(buf.hasRemaining()){
            int length=buf.getInt(),end=buf.position()+length;
            if(y+line<=pad || y>=pad+rows*line){buf.position(end);y+=line;continue;}
            while(buf.position()<end){
                float x=buf.getInt()*cell-left+pad;
                int fgValue=buf.getInt(),bgValue=buf.getInt();
                int style=buf.get()&255;
                float w=(style&3)*cell;
                int n=buf.getInt(),at=buf.position();
                buf.position(at+n);
                boolean bold=(style&4)!=0,inverse=(style&32)!=0,caret=(style&64)!=0,dim=(style&128)!=0;
                if(caret){caretX=x;caretY=y;}
                if(x+w<0 || x>getWidth())continue;
                if(inverse){int swap=fgValue;fgValue=bgValue;bgValue=swap;}
                boolean fgDefault=fgValue>>>24==2;
                int bg=bgValue>>>24==2?(inverse?foreground:background):resolve(bgValue);
                boolean filled=caret && block;
                if(filled){
                    paint.setColor(theme.cursor);
                    canvas.drawRect(x,y,x+w,y+line,paint);
                }else if(bg!=background){
                    paint.setColor(0xff000000|bg);
                    canvas.drawRect(x,y,x+w,y+line,paint);
                }
                if(n>0){
                    // As xterm's DOM renderer: bold makes 0-7 bright; the default colour is the
                    // theme's foreground even when inverse; dim text is drawn at half opacity.
                    if(bold && fgValue>>>24==1 && (fgValue&255)<8)fgValue+=8;
                    int fg=fgDefault?foreground:resolve(fgValue);
                    String text=new String(frame,at,n,StandardCharsets.UTF_8);
                    int code=text.codePointAt(0);
                    boolean glyph=code>=0x2500 && code<=0x259f || code>=0xe0a4 && code<=0xe0d6;
                    int better=glyph?-1:adjusted(bg,fg,dim);
                    int color=better>=0?better:fgDefault && inverse?background:fg;
                    int alpha=better<0 && dim && fgValue>>>24!=0?0x80000000:0xff000000;
                    // The focused block cursor shows its character in the background colour (cursorAccent).
                    paint.setColor(filled?theme.termBackground|0xff000000:alpha|color);
                    paint.setFakeBoldText(bold);
                    paint.setUnderlineText((style&8)!=0);
                    paint.setTextSkewX((style&16)!=0?-0.2f:0);
                    canvas.drawText(text,x,y+baseline,paint);
                    paint.setFakeBoldText(false);
                    paint.setUnderlineText(false);
                    paint.setTextSkewX(0);
                }
                if(caret && cursor && !block){
                    // An unfocused xterm draws its block cursor as an outline.
                    float stroke=density;
                    paint.setStyle(Paint.Style.STROKE);
                    paint.setStrokeWidth(stroke);
                    paint.setColor(theme.cursor);
                    canvas.drawRect(x+stroke/2,y+stroke/2,x+w-stroke/2,y+line-stroke/2,paint);
                    paint.setStyle(Paint.Style.FILL);
                }
            }
            y+=line;
        }
        if(!composing.isEmpty() && caretY>=0){
            // xterm's .composition-view: white on black at the cursor, kept on screen.
            float w=paint.measureText(composing),x=Math.max(0,Math.min(caretX,getWidth()-w));
            paint.setColor(0xff000000);
            canvas.drawRect(x,caretY,x+w,caretY+line,paint);
            paint.setColor(0xffffffff);
            canvas.drawText(composing,x,caretY+baseline,paint);
        }
        canvas.restore();
        int behind=Math.round(pos/line);
        if(behind>0){
            // Scrolled back: a tap here returns to the newest output.
            ui.setTextSize(android.util.TypedValue.applyDimension(android.util.TypedValue.COMPLEX_UNIT_SP,12,getResources().getDisplayMetrics()));
            String notice=behind+" 行前  ↓";
            float margin=8*density,width=ui.measureText(notice)+20*density,top=margin,bottom=top+26*density;
            pill.set(getWidth()-margin-width,top,getWidth()-margin,bottom);
            float radius=8*density;
            ui.setStyle(Paint.Style.FILL);
            ui.setColor(theme.toast);
            canvas.drawRoundRect(pill,radius,radius,ui);
            ui.setStyle(Paint.Style.STROKE);
            ui.setStrokeWidth(density);
            ui.setColor(theme.sheetBorder);
            canvas.drawRoundRect(pill,radius,radius,ui);
            ui.setStyle(Paint.Style.FILL);
            ui.setColor(theme.text);
            Paint.FontMetrics f=ui.getFontMetrics();
            canvas.drawText(notice,pill.left+10*density,pill.centerY()-(f.ascent+f.descent)/2,ui);
            pillShown=true;
        }
    }
}
