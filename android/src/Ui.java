package app.cmdn;

import android.content.Context;
import android.graphics.*;
import android.graphics.drawable.*;
import android.text.InputType;
import android.text.TextUtils;
import android.util.TypedValue;
import android.view.*;
import android.widget.*;

/** Views in the phone web app's visual language (src/remote/style.css), in the current theme. CSS px are dp. */
final class Ui {
    final Main a;
    final Display.Theme t;
    Ui(Main a) { this.a = a; t = a.display.theme(); }

    int dp(float n) { return Math.round(n * a.getResources().getDisplayMetrics().density); }
    static Typeface weight(int w) { return w == 400 ? Typeface.DEFAULT : Typeface.create(Typeface.DEFAULT, w, false); }
    static LinearLayout.LayoutParams lp(int w, int h) { return new LinearLayout.LayoutParams(w, h); }
    static LinearLayout.LayoutParams fill() { return new LinearLayout.LayoutParams(0, -2, 1); }
    static <T extends ViewGroup.MarginLayoutParams> T margins(T p, int l, int t, int r, int b) { p.setMargins(l, t, r, b); return p; }

    TextView text(CharSequence s, float sp, int color, int weight) {
        TextView v = new TextView(a);
        v.setText(s); v.setTextSize(sp); v.setTextColor(color); v.setTypeface(weight(weight));
        v.setIncludeFontPadding(false);
        // Japanese comes from a fallback font with taller metrics; keep CSS's line-height of 1.45.
        v.setFallbackLineSpacing(false);
        v.setLineHeight(Math.round(TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP, sp * 1.45f, a.getResources().getDisplayMetrics())));
        return v;
    }
    static <T extends TextView> T truncate(T v) {
        v.setSingleLine(true); v.setEllipsize(TextUtils.TruncateAt.END);
        return v;
    }
    GradientDrawable box(int fill, int stroke, float radius) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(fill);
        if (stroke != 0) d.setStroke(dp(1), stroke);
        d.setCornerRadius(dp(radius));
        return d;
    }
    // The web's :active and :focus backgrounds.
    static Drawable states(int state, Drawable on, Drawable off) {
        StateListDrawable s = new StateListDrawable();
        s.addState(new int[]{state}, on);
        s.addState(new int[0], off);
        return s;
    }
    static Drawable pressable(Drawable pressed, Drawable normal) { return states(android.R.attr.state_pressed, pressed, normal); }
    static Drawable spacer(int size) {
        GradientDrawable d = new GradientDrawable();
        d.setSize(size, size);
        return d;
    }
    // A CSS gap between children.
    LinearLayout layout(int orientation, float gap) {
        LinearLayout l = new LinearLayout(a);
        l.setOrientation(orientation);
        if (orientation == LinearLayout.HORIZONTAL) l.setGravity(Gravity.CENTER_VERTICAL);
        if (gap > 0) { l.setDividerDrawable(spacer(dp(gap))); l.setShowDividers(LinearLayout.SHOW_DIVIDER_MIDDLE); }
        return l;
    }
    LinearLayout row(float gap) { return layout(LinearLayout.HORIZONTAL, gap); }
    LinearLayout column(float gap) { return layout(LinearLayout.VERTICAL, gap); }
    View rule() {
        View v = new View(a);
        v.setBackgroundColor(t.line);
        v.setLayoutParams(lp(-1, dp(1)));
        return v;
    }
    // A focused container out of touch mode (adb input, a hardware keyboard) would grey the whole page.
    static ScrollView scroll(Context c) { ScrollView v = new ScrollView(c); v.setDefaultFocusHighlightEnabled(false); return v; }
    static void click(View v, Runnable r) { v.setClickable(true); v.setOnClickListener(x -> r.run()); }

    Drawable icon(String name, int color) {
        Drawable d = a.getDrawable(a.getResources().getIdentifier("i_" + name, "drawable", a.getPackageName())).mutate();
        d.setTint(color);
        return d;
    }
    ImageView icon(String name, int color, float size) {
        ImageView v = new ImageView(a);
        v.setImageDrawable(icon(name, color));
        v.setScaleType(ImageView.ScaleType.FIT_CENTER);
        v.setLayoutParams(lp(dp(size), dp(size)));
        return v;
    }
    int shellColor(String shell) { return t.shell(shell); }
    ImageView shell(String shell, float size) {
        return icon("powershell".equals(shell) || "wsl".equals(shell) ? shell : "cmd", t.shell(shell), size);
    }
    // .icon-button: a 20dp icon; pressed is aria-pressed=true.
    ImageView iconButton(String name, String label, float size, boolean pressed, Runnable r) {
        ImageView v = new ImageView(a);
        v.setImageDrawable(icon(name, pressed ? t.text : t.secondary));
        int pad = dp((size - 20) / 2);
        v.setPadding(pad, pad, pad, pad);
        v.setScaleType(ImageView.ScaleType.FIT_CENTER);
        v.setBackground(pressable(box(pressed ? t.selection : t.hover, 0, 8), box(pressed ? t.selection : 0, 0, 8)));
        v.setContentDescription(label);
        v.setTooltipText(label);
        v.setLayoutParams(lp(dp(size), dp(size)));
        click(v, r);
        return v;
    }
    // .primary-button
    TextView primary(String label, Runnable r) {
        TextView v = text(label, 15, t.text, 600);
        v.setGravity(Gravity.CENTER);
        v.setMinHeight(dp(46));
        v.setPadding(dp(20), dp(6), dp(20), dp(6));
        v.setBackground(pressable(box(t.pressed, t.secondary, 8), box(t.selection, t.secondary, 8)));
        click(v, r);
        return v;
    }
    // .update-button and .start-button: a control-coloured button.
    TextView control(String label, float sp, float height, Runnable r) {
        TextView v = text(label, sp, t.text, 400);
        v.setGravity(Gravity.CENTER);
        v.setMinHeight(dp(height));
        v.setPadding(dp(12), 0, dp(12), 0);
        v.setBackground(pressable(box(t.selection, t.controlBorder, 6), box(t.control, t.controlBorder, 6)));
        click(v, r);
        return v;
    }
    // .text-button
    TextView link(String label, Runnable r) {
        TextView v = text(label, 13, t.secondary, 400);
        v.setPaintFlags(v.getPaintFlags() | Paint.UNDERLINE_TEXT_FLAG);
        v.setPadding(dp(10), dp(10), dp(10), dp(10));
        v.setGravity(Gravity.CENTER);
        click(v, r);
        return v;
    }
    // .field-label
    TextView label(String s) {
        TextView v = text(s, 13, t.secondary, 400);
        v.setLayoutParams(margins(lp(-1, -2), 0, dp(10), 0, 0));
        return v;
    }
    // .form-error, shown once there is something to say.
    TextView error() {
        TextView v = text("", 14, t.error, 400);
        v.setVisibility(View.GONE);
        return v;
    }
    // .field-input
    EditText field(String hint, float sp, float minHeight, float radius) {
        EditText v = new EditText(a);
        v.setHint(hint);
        v.setTextSize(sp);
        v.setTextColor(t.text);
        v.setHintTextColor(t.secondary);
        v.setHighlightColor(t.pressed);
        v.setSingleLine(true);
        v.setMinHeight(dp(minHeight));
        v.setPadding(dp(12), dp(8), dp(12), dp(8));
        v.setBackground(states(android.R.attr.state_focused, box(t.control, t.highlight, radius), box(t.control, t.controlBorder, radius)));
        GradientDrawable caret = new GradientDrawable();
        caret.setColor(t.text);
        caret.setSize(dp(2), 1);
        v.setTextCursorDrawable(caret);
        v.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        v.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        return v;
    }
    // .key; pressed is aria-pressed=true (Ctrl).
    TextView key(String label, String description, boolean pressed, Runnable r) {
        TextView v = text(label, 14, t.text, 400);
        v.setGravity(Gravity.CENTER);
        v.setMinWidth(dp(40));
        v.setPadding(dp(9), 0, dp(9), 0);
        v.setFontFeatureSettings("tnum");
        v.setContentDescription(description);
        v.setLayoutParams(lp(-2, dp(36)));
        keyStyle(v, pressed);
        click(v, r);
        return v;
    }
    void keyStyle(TextView v, boolean pressed) {
        v.setTextColor(pressed ? t.pressedText : t.text);
        v.setBackground(pressed ? box(t.pressed, t.highlight, 6) : pressable(box(t.selection, t.controlBorder, 6), box(t.control, t.controlBorder, 6)));
    }
    // A check box drawn like the web's controls.
    LinearLayout check(String label, boolean checked, java.util.function.Consumer<Boolean> changed) {
        LinearLayout row = row(10);
        ImageView mark = new ImageView(a);
        int pad = dp(2);
        mark.setPadding(pad, pad, pad, pad);
        mark.setLayoutParams(lp(dp(20), dp(20)));
        row.addView(mark); row.addView(text(label, 14, t.text, 400), fill());
        row.setMinimumHeight(dp(44));
        boolean[] on = {checked};
        Runnable paint = () -> {
            mark.setImageDrawable(on[0] ? icon("check", t.onText) : null);
            mark.setBackground(on[0] ? box(t.text, t.text, 4) : box(t.control, t.controlBorder, 4));
        };
        paint.run();
        row.setContentDescription(label);
        click(row, () -> { on[0] = !on[0]; paint.run(); changed.accept(on[0]); });
        return row;
    }

    // .segmented: one choice of several, the chosen one raised.
    LinearLayout segmented(String[] labels, int checked, float sp, float height, java.util.function.IntConsumer pick) {
        LinearLayout bar = row(2);
        bar.setPadding(dp(2), dp(2), dp(2), dp(2));
        bar.setBackground(box(t.control, t.controlBorder, 10));
        for (int i = 0; i < labels.length; i++) {
            boolean on = i == checked;
            TextView segment = text(labels[i], sp, on ? t.pressedText : t.secondary, on ? 600 : 400);
            segment.setGravity(Gravity.CENTER);
            segment.setMinHeight(dp(height));
            segment.setLineHeight(Math.round(segment.getTextSize() * 1.2f));
            if (on) segment.setBackground(box(t.pressed, 0, 8));
            segment.setContentDescription(labels[i]);
            segment.setSelected(on);
            int index = i;
            click(segment, () -> pick.accept(index));
            bar.addView(segment, fill());
        }
        return bar;
    }

    /** The web's width: min(max, 100%). */
    static final class Column extends LinearLayout {
        private final int max;
        Column(Context c, int max) { super(c); this.max = max; setOrientation(VERTICAL); }
        @Override protected void onMeasure(int w, int h) {
            if (MeasureSpec.getSize(w) > max) w = MeasureSpec.makeMeasureSpec(max, MeasureSpec.EXACTLY);
            super.onMeasure(w, h);
        }
    }

    /** .activity-icon[data-activity=working], at a larger size. */
    static final class Spinner extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final int color, track;
        private final RectF oval = new RectF();
        Spinner(Context c, int color, int track) {
            super(c); this.color = color; this.track = track;
            paint.setStyle(Paint.Style.STROKE);
        }
        @Override protected void onDraw(Canvas canvas) {
            // .activity-icon[data-activity=working]: a 2px ring on 12px.
            float stroke = getWidth() / 6f;
            paint.setStrokeWidth(stroke);
            oval.set(stroke / 2, stroke / 2, getWidth() - stroke / 2, getHeight() - stroke / 2);
            float angle = android.os.SystemClock.uptimeMillis() % 800 * 360f / 800;
            paint.setColor(track);
            canvas.drawArc(oval, angle - 45, 90, false, paint);
            paint.setColor(color);
            canvas.drawArc(oval, angle + 45, 270, false, paint);
            if (!android.animation.ValueAnimator.areAnimatorsEnabled()) return;
            postInvalidateOnAnimation();
        }
    }
    Spinner spinner(float size) {
        Spinner s = new Spinner(a, t.highlight, t.spinnerTrack);
        s.setLayoutParams(lp(dp(size), dp(size)));
        return s;
    }

    private static final java.util.Map<String, String> ACTIVITY = java.util.Map.of("working", "処理中", "blocked", "応答待ち", "ready", "入力待ち");
    // .activity: what the PC says a pane is doing; the terminal header shows the icon only.
    View activity(String activity, boolean label) {
        String name = ACTIVITY.get(activity);
        if (name == null) return null;
        View icon;
        if ("working".equals(activity)) icon = spinner(12);
        else {
            // ready: a ring, blocked: a dot, both scaled to 0.65 of 12px.
            GradientDrawable d = new GradientDrawable();
            d.setShape(GradientDrawable.OVAL);
            if ("ready".equals(activity)) d.setStroke(Math.max(1, dp(1)), t.secondary);
            else d.setColor(t.warning);
            icon = new View(a);
            icon.setBackground(d);
            int inset = dp(12) - dp(7.8f);
            LinearLayout.LayoutParams p = lp(dp(7.8f), dp(7.8f));
            p.setMargins(inset / 2, inset / 2, inset - inset / 2, inset - inset / 2);
            icon.setLayoutParams(p);
        }
        LinearLayout row = row(5);
        row.addView(icon);
        if (label) row.addView(text(name, 12, "blocked".equals(activity) ? t.warning : t.secondary, 400));
        row.setContentDescription(name);
        return row;
    }
}
