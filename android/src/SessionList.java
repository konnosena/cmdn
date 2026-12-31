package app.cmdn;

import android.graphics.drawable.GradientDrawable;
import android.text.*;
import android.view.*;
import android.view.inputmethod.*;
import android.widget.*;
import java.text.Normalizer;
import java.time.*;
import java.util.*;
import java.util.function.Consumer;
import org.json.*;

/** The PC's Claude Code, Codex, agy and OpenCode sessions, as the phone web app's session view shows them. */
final class SessionList {
    static final class Item {
        final String tool, id, title, folder, path;
        final long updated;
        Item(String tool, String id, String title, String folder, String path, long updated) {
            this.tool = tool; this.id = id; this.title = title; this.folder = folder; this.path = path; this.updated = updated;
        }
        String key() { return tool + ":" + id; }
    }

    // A tool the PC adds later still shows, under its own id.
    private static final Map<String, String> TOOLS = Map.of("claude", "Claude", "codex", "Codex", "agy", "agy", "opencode", "OpenCode");
    static String toolLabel(String tool) { return TOOLS.getOrDefault(tool, tool); }
    static final String[] GROUPS = {"今日", "昨日", "過去7日間", "それ以前"};

    // The PC checks the id again and takes the folder only from its own scan; this only drops what could not be shown.
    static List<Item> parse(JSONArray items) {
        List<Item> result = new ArrayList<>();
        for (int i = 0; items != null && i < items.length(); i++) {
            JSONObject o = items.optJSONObject(i);
            if (o == null) continue;
            Object tool = o.opt("tool"), id = o.opt("id"), title = o.opt("title"), folder = o.opt("folder"), path = o.opt("path");
            Object updated = o.opt("updated");
            if (!(tool instanceof String) || !((String) tool).matches("[a-z][a-z0-9-]{0,31}")) continue;
            if (!(id instanceof String) || ((String) id).isEmpty() || ((String) id).length() > 200) continue;
            if (!(title instanceof String) || !(folder instanceof String) || !(path instanceof String)) continue;
            if (!(updated instanceof Number) || !Double.isFinite(((Number) updated).doubleValue())) continue;
            result.add(new Item((String) tool, (String) id, (String) title, (String) folder, (String) path, ((Number) updated).longValue()));
        }
        return result;
    }

    private static LocalDateTime local(long time) { return Instant.ofEpochMilli(time).atZone(ZoneId.systemDefault()).toLocalDateTime(); }
    // Calendar days between two times, so that 23:59 and 00:01 are a day apart.
    private static long days(long time, long now) {
        return Duration.between(local(time).toLocalDate().atStartOfDay(), local(now).toLocalDate().atStartOfDay()).toDays();
    }
    static int group(long time, long now) {
        long d = days(time, now);
        return d <= 0 ? 0 : d == 1 ? 1 : d < 7 ? 2 : 3;
    }
    private static String clock(long time) {
        LocalDateTime t = local(time);
        return t.getHour() + ":" + String.format(Locale.ROOT, "%02d", t.getMinute());
    }
    static String relativeTime(long time, long now) {
        long d = days(time, now);
        if (d <= 0) {
            long minutes = Math.floorDiv(now - time, 60000);
            if (minutes < 1) return "たった今";
            return minutes < 60 ? minutes + "分前" : clock(time);
        }
        if (d == 1) return "昨日 " + clock(time);
        LocalDateTime t = local(time);
        String day = t.getMonthValue() + "/" + t.getDayOfMonth();
        return t.getYear() == local(now).getYear() ? day : t.getYear() + "/" + day;
    }
    private static String normalize(String text) { return Normalizer.normalize(text, Normalizer.Form.NFKC).toLowerCase(Locale.ROOT); }
    // Every word of the query, in the title, the folder or the tool's name.
    static List<Item> match(List<Item> items, String query) {
        String[] terms = normalize(query).trim().split("\\s+");
        if (terms.length == 0 || terms[0].isEmpty()) return items;
        List<Item> result = new ArrayList<>();
        for (Item item : items) {
            String text = normalize(item.title + " " + item.folder + " " + toolLabel(item.tool));
            boolean all = true;
            for (String term : terms) if (!text.contains(term)) { all = false; break; }
            if (all) result.add(item);
        }
        return result;
    }

    // The rows the list shows: a date group's title, a session, or one line saying why there are none.
    private static final int GROUP = 0, ROW = 1, MESSAGE = 2;
    private static final class Entry {
        final int type;
        final String text;
        final Item item;
        final boolean first;
        Entry(int type, String text, Item item, boolean first) { this.type = type; this.text = text; this.item = item; this.first = first; }
    }

    private final Main a;
    private final Ui u;
    private final Consumer<Item> pick;
    private final Consumer<String> typed;
    private final List<Entry> entries = new ArrayList<>();
    private final ListView list;
    private final EditText search;
    private final ImageView clear;
    private final Adapter adapter = new Adapter();
    private List<Item> items;
    private String message = "";
    private int restorePosition, restoreTop;
    private String shown;
    /** The search bar and the list, ending with the footer. */
    final LinearLayout view;

    SessionList(Main a, View footer, String query, int position, int top, Consumer<Item> pick, Consumer<String> typed) {
        this.a = a; this.pick = pick; this.typed = typed;
        u = new Ui(a);
        restorePosition = position; restoreTop = top;
        view = u.column(0);

        // .session-search
        LinearLayout bar = u.row(8);
        bar.setMinimumHeight(u.dp(42));
        bar.setPadding(u.dp(12), 0, u.dp(4), 0);
        GradientDrawable normal = u.box(u.t.control, u.t.controlBorder, 8), focused = u.box(u.t.control, u.t.highlight, 8);
        bar.setBackground(normal);
        bar.addView(u.icon("search", u.t.secondary, 18));
        search = u.field("検索", 16, 40, 8);
        search.setBackground(null);
        search.setPadding(0, 0, 0, 0);
        search.setImeOptions(EditorInfo.IME_ACTION_SEARCH | EditorInfo.IME_FLAG_NO_EXTRACT_UI);
        search.setContentDescription("セッションを検索");
        search.setText(query);
        search.setOnFocusChangeListener((v, has) -> bar.setBackground(has ? focused : normal));
        search.setOnEditorActionListener((v, id, event) -> { blur(); return true; });
        bar.addView(search, new LinearLayout.LayoutParams(0, u.dp(40), 1));
        clear = u.iconButton("close", "検索をクリア", 34, false, () -> { search.setText(""); search.requestFocus(); });
        int pad = u.dp(9);
        clear.setPadding(pad, pad, pad, pad);
        clear.setVisibility(query.isEmpty() ? View.GONE : View.VISIBLE);
        bar.addView(clear);
        search.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) {}
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) {}
            @Override public void afterTextChanged(Editable s) {
                clear.setVisibility(s.length() == 0 ? View.GONE : View.VISIBLE);
                typed.accept(s.toString());
                rebuild();
                list.setSelection(0);
            }
        });
        view.addView(bar, Ui.margins(Ui.lp(-1, -2), u.dp(12), u.dp(10), u.dp(12), u.dp(4)));

        list = new ListView(a);
        list.setDivider(null);
        list.setSelector(new android.graphics.drawable.ColorDrawable(0));
        list.setCacheColorHint(0);
        list.setDefaultFocusHighlightEnabled(false);
        list.setItemsCanFocus(true);
        list.addFooterView(footer, null, false);
        list.setAdapter(adapter);
        view.addView(list, new LinearLayout.LayoutParams(-1, 0, 1));
    }

    int position() { return list.getFirstVisiblePosition(); }
    int top() { View first = list.getChildAt(0); return first == null ? 0 : first.getTop(); }
    void blur() {
        a.getSystemService(InputMethodManager.class).hideSoftInputFromWindow(search.getWindowToken(), 0);
        search.clearFocus();
    }

    /** The sessions the PC sent, or null with what to say until it answers. */
    void show(List<Item> items, String message) {
        this.items = items;
        this.message = message;
        rebuild();
    }

    private void rebuild() {
        long now = System.currentTimeMillis();
        List<Entry> next = new ArrayList<>();
        StringBuilder signature = new StringBuilder();
        if (items == null) {
            if (!message.isEmpty()) next.add(new Entry(MESSAGE, message, null, true));
        } else {
            List<Item> matched = match(items, search.getText().toString());
            int last = -1;
            for (Item item : matched) {
                int g = group(item.updated, now);
                if (g != last) { next.add(new Entry(GROUP, GROUPS[g], null, next.isEmpty())); last = g; }
                next.add(new Entry(ROW, relativeTime(item.updated, now), item, false));
            }
            if (next.isEmpty()) next.add(new Entry(MESSAGE, "セッションはありません", null, true));
        }
        for (Entry e : next) {
            signature.append(e.type).append('\u0001').append(e.text).append('\u0001');
            if (e.item != null) signature.append(e.item.key()).append('\u0001').append(e.item.title).append('\u0001').append(e.item.folder).append('\u0002');
        }
        // A poll that changed nothing leaves the list alone.
        if (signature.toString().equals(shown)) return;
        shown = signature.toString();
        entries.clear();
        entries.addAll(next);
        adapter.notifyDataSetChanged();
        if (restorePosition >= 0 && items != null) {
            list.setSelectionFromTop(restorePosition, restoreTop);
            restorePosition = -1;
        }
    }

    private final class Adapter extends BaseAdapter {
        @Override public int getCount() { return entries.size(); }
        @Override public Object getItem(int position) { return entries.get(position); }
        @Override public long getItemId(int position) { return position; }
        @Override public int getViewTypeCount() { return 3; }
        @Override public int getItemViewType(int position) { return entries.get(position).type; }
        @Override public boolean areAllItemsEnabled() { return false; }
        @Override public boolean isEnabled(int position) { return false; }
        @Override public View getView(int position, View convert, ViewGroup parent) {
            Entry e = entries.get(position);
            if (e.type == ROW) return row(e, convert);
            TextView v;
            if (e.type == GROUP) {
                // .session-group-title
                v = u.text(e.text, 13, u.t.secondary, 600);
                v.setPadding(u.dp(16), u.dp(e.first ? 8 : 16), u.dp(16), u.dp(4));
                v.setAccessibilityHeading(true);
            } else {
                v = u.text(e.text, 15, u.t.secondary, 400);
                v.setGravity(Gravity.CENTER);
                v.setPadding(u.dp(16), u.dp(24), u.dp(16), u.dp(24));
            }
            return v;
        }
    }

    private static final class Holder {
        TextView title, folder, tool, time;
        View dot;
        Item item;
    }
    // .session-row: the title, then the folder, the tool and the time.
    private View row(Entry e, View convert) {
        Holder h;
        LinearLayout row;
        if (convert != null && convert.getTag() instanceof Holder) {
            row = (LinearLayout) convert;
            h = (Holder) convert.getTag();
        } else {
            h = new Holder();
            row = u.column(3);
            row.setGravity(Gravity.CENTER_VERTICAL);
            row.setMinimumHeight(u.dp(58));
            row.setPadding(u.dp(16), u.dp(8), u.dp(16), u.dp(8));
            row.setBackground(Ui.pressable(u.box(u.t.hover, 0, 0), null));
            h.title = Ui.truncate(u.text("", 15, u.t.text, 500));
            row.addView(h.title);
            LinearLayout meta = u.row(10);
            h.folder = Ui.truncate(u.text("", 12, u.t.secondary, 400));
            meta.addView(h.folder, Ui.fill());
            LinearLayout tool = u.row(5);
            h.dot = new View(a);
            tool.addView(h.dot, u.dp(7), u.dp(7));
            h.tool = u.text("", 12, u.t.secondary, 400);
            tool.addView(h.tool);
            meta.addView(tool);
            h.time = u.text("", 12, u.t.secondary, 400);
            h.time.setFontFeatureSettings("tnum");
            meta.addView(h.time);
            row.addView(meta);
            row.setTag(h);
            Ui.click(row, () -> { if (h.item != null) pick.accept(h.item); });
        }
        Item item = e.item;
        h.item = item;
        h.title.setText(item.title);
        h.folder.setText(item.folder);
        h.tool.setText(toolLabel(item.tool));
        GradientDrawable dot = new GradientDrawable();
        dot.setShape(GradientDrawable.OVAL);
        dot.setColor(u.t.tool(item.tool));
        h.dot.setBackground(dot);
        h.time.setText(e.text);
        row.setContentDescription(item.title + "、" + item.folder + "、" + toolLabel(item.tool) + "、" + e.text);
        return row;
    }
}
