package app.cmdn;

import android.content.SharedPreferences;

/** Text size, line spacing, colour theme and cmdの幅 on this phone, as in src/remote/display.js. */
final class Display {
    static final String[] SIZE_IDS = {"small","medium","large","huge"}, SIZE_LABELS = {"小","中","大","特大"};
    static final int[] SIZES = {12,14,16,18};
    static final String[] SPACING_IDS = {"normal","relaxed"}, SPACING_LABELS = {"標準","ゆったり"};
    static final float[] SPACINGS = {1.15f,1.35f};
    // cmdの幅: the phone takes the pane's width while it shows it, or never does and wraps the PC's lines.
    static final String[] WIDTH_IDS = {"phone","pc"}, WIDTH_LABELS = {"スマホに合わせる","PCのまま"};
    static final int PHONE = 0, PC = 1;

    static final class Theme {
        final String id, label;
        final float contrast;
        final boolean light;
        // style.css's variables for the same data-theme.
        final int background, control, line, controlBorder, text, onText, secondary, highlight, hover, selection,
            pressed, pressedText, checked, error, warning, shellCmd, shellPowershell, shellWsl, sheet, sheetBorder,
            backdrop, shadow, toast, spinnerTrack, toolClaude, toolCodex, toolAgy, toolOpencode;
        // display.js's xterm theme.
        final int termBackground, foreground, cursor;
        final int[] ansi;
        Theme(String id, String label, float contrast, boolean light, String page, String terminal) {
            this.id = id; this.label = label; this.contrast = contrast; this.light = light;
            int[] p = colors(page), t = colors(terminal);
            background = p[0]; control = p[1]; line = p[2]; controlBorder = p[3]; text = p[4]; onText = p[5];
            secondary = p[6]; highlight = p[7]; hover = p[8]; selection = p[9]; pressed = p[10]; pressedText = p[11];
            checked = p[12]; error = p[13]; warning = p[14]; shellCmd = p[15]; shellPowershell = p[16]; shellWsl = p[17];
            sheet = p[18]; sheetBorder = p[19]; backdrop = p[20]; shadow = p[21]; toast = p[22]; spinnerTrack = p[23];
            toolClaude = p[24]; toolCodex = p[25]; toolAgy = p[26]; toolOpencode = p[27];
            termBackground = t[0]; foreground = t[1]; cursor = t[2];
            ansi = java.util.Arrays.copyOfRange(t, 3, 19);
        }
        int shell(String shell) {
            return "powershell".equals(shell) ? shellPowershell : "wsl".equals(shell) ? shellWsl : shellCmd;
        }
        /** The dot beside a session's tool; a tool the PC adds later gets the secondary colour. */
        int tool(String tool) {
            switch (tool) {
                case "claude": return toolClaude;
                case "codex": return toolCodex;
                case "agy": return toolAgy;
                case "opencode": return toolOpencode;
                default: return secondary;
            }
        }
    }

    // Page: background control line control-border text on-text secondary highlight hover selection pressed
    // pressed-text checked error warning shell-cmd shell-powershell shell-wsl sheet sheet-border backdrop shadow
    // toast spinner-track tool-claude tool-codex tool-agy tool-opencode. Terminal: background foreground cursor, then black..white, brightBlack..brightWhite.
    static final Theme[] THEMES = {
        new Theme("dark", "ダーク", 4.5f, false,
            "#000 #111 #303030 #484848 #f0f0f0 #000 #b0b0b0 #d9d9d9 #181818 #222 #3a3a3a #fff #ffffff10 #ffa2aa #ffcc75 #d0d0d0 #6cb6ff #f0a35e #1c1c1c #3d3d3d #000b #000c #2b2b2b #484848 #d97757 #7fb2ff #b49cff #5fc9a0",
            "#000000 #f0f0f0 #f0f0f0 #1c1c1c #f07d86 #81cb9e #e8bc7f #82b6fa #c3a6ed #78cad9 #dce5ee #899bae #ff9da5 #a0ddb4 #ffd194 #a3ccff #dfbfff #9ee5ee #f4f8fd"),
        new Theme("soft", "やわらかダーク", 4.5f, false,
            "#24211e #2c2925 #3b3631 #5a534b #e4dccf #24211e #a89f93 #d4ccbf #2e2a26 #38332e #4a443d #f3ede3 #fff3e00f #f3a59b #e8c27a #d4ccbf #8fb8e6 #e8a873 #2d2a26 #4a443d #0009 #0009 #3a3631 #5a534b #d97757 #7fb2ff #b49cff #5fc9a0",
            "#24211e #e4dccf #e2bb78 #3a3531 #e98a7f #a8c68a #e2bb78 #8fb0d6 #cda0c6 #8cc2b5 #d4ccbf #9a9084 #f3a59b #bed8a2 #efcf96 #aac6e6 #ddb8d7 #a7d6ca #f3ede3"),
        new Theme("light", "ライト", 7f, true,
            "#f6f2e9 #fffdf8 #e0d8c9 #c8bfad #2a2723 #f6f2e9 #665f55 #3d3a34 #ebe5d8 #e6dfd0 #d9cfba #1c1a17 #2a27230d #b3261e #8a5a00 #4a463f #1f5fb0 #a3560f #fffdf8 #d6cdbb #2a272366 #3a2f1a33 #fffdf8 #c8bfad #b74c29 #316dc6 #7658d5 #2a7c5c",
            "#f6f2e9 #2a2723 #2a2723 #2a2723 #a8322a #336d22 #7a5500 #2955a3 #7f3797 #166873 #d9d2c4 #6e675d #c2392e #387d26 #8c6408 #3268c0 #9a45b3 #1b7682 #ebe5d9"),
        new Theme("contrast", "ハイコントラスト", 7f, false,
            "#000 #000 #8c8c8c #d0d0d0 #fff #000 #e6e6e6 #fff #262626 #333 #fff #000 #ffffff24 #ffa3a3 #ffe066 #fff #a8ccff #ffb870 #000 #fff #000c #000 #000 #5a5a5a #d97757 #7fb2ff #b49cff #5fc9a0",
            "#000000 #ffffff #ffff55 #3c3c3c #ff7b7b #5ff25f #ffff55 #75adff #ff80ff #55ffff #e8e8e8 #b4b4b4 #ffa3a3 #a0ffa0 #ffffa8 #a8ccff #ffb0ff #a8ffff #ffffff"),
    };

    int size = 1, spacing = 0, theme = 0, width = PHONE;

    int font() { return SIZES[size]; }
    float lineHeight() { return SPACINGS[spacing]; }
    Theme theme() { return THEMES[theme]; }

    static Display load(SharedPreferences prefs) {
        Display d = new Display();
        d.size = find(SIZE_IDS, prefs.getString("size", null), 1);
        d.spacing = find(SPACING_IDS, prefs.getString("spacing", null), 0);
        String[] ids = new String[THEMES.length];
        for (int i = 0; i < ids.length; i++) ids[i] = THEMES[i].id;
        d.theme = find(ids, prefs.getString("theme", null), 0);
        // 0.6.0's 折り返し (画面の幅 or PCと同じ幅) gave two ways to read the PC's width; both start on スマホに合わせる,
        // where nothing is wrapped or cut off.
        d.width = find(WIDTH_IDS, prefs.getString("width", null), PHONE);
        // 0.3.0 kept a free font size from pinching: start from the nearest choice.
        if (!prefs.contains("size") && prefs.contains("font")) d.size = nearest(prefs.getFloat("font", 14));
        return d;
    }
    void save(SharedPreferences prefs) {
        prefs.edit().putString("size", SIZE_IDS[size]).putString("spacing", SPACING_IDS[spacing])
            .putString("theme", THEMES[theme].id).putString("width", WIDTH_IDS[width]).remove("fixed").remove("font").apply();
    }
    private static int find(String[] ids, String id, int fallback) {
        for (int i = 0; i < ids.length; i++) if (ids[i].equals(id)) return i;
        return fallback;
    }
    static int nearest(float font) {
        int best = 0;
        for (int i = 1; i < SIZES.length; i++)
            if (Math.abs(Math.log(SIZES[i] / font)) < Math.abs(Math.log(SIZES[best] / font))) best = i;
        return best;
    }

    // CSS hex: #rgb, #rgba, #rrggbb or #rrggbbaa, to Android ARGB.
    static int color(String css) {
        String hex = css.substring(1);
        if (hex.length() <= 4) {
            StringBuilder b = new StringBuilder();
            for (char c : hex.toCharArray()) b.append(c).append(c);
            hex = b.toString();
        }
        long v = Long.parseLong(hex, 16);
        return hex.length() == 8 ? (int)((v & 0xff) << 24 | v >>> 8) : (int)(0xff000000L | v);
    }
    private static int[] colors(String list) {
        String[] parts = list.split(" ");
        int[] out = new int[parts.length];
        for (int i = 0; i < parts.length; i++) out[i] = color(parts[i]);
        return out;
    }

    // xterm.js 6.0.0's minimum contrast (common/Color.ts), on 0xRRGGBB values.
    static double luminance(int rgb) {
        return channel(rgb >> 16 & 255) * 0.2126 + channel(rgb >> 8 & 255) * 0.7152 + channel(rgb & 255) * 0.0722;
    }
    private static double channel(int c) {
        double s = c / 255.0;
        return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    }
    static double ratio(double a, double b) { return a < b ? (b + 0.05) / (a + 0.05) : (a + 0.05) / (b + 0.05); }
    /** The foreground moved to reach the ratio against the background, or -1 if it already does. */
    static int ensureContrast(int bg, int fg, double ratio) {
        double bgL = luminance(bg), fgL = luminance(fg);
        if (ratio(bgL, fgL) >= ratio) return -1;
        boolean darker = fgL < bgL;
        int a = darker ? reduce(bg, fg, ratio) : increase(bg, fg, ratio);
        double aRatio = ratio(bgL, luminance(a));
        if (aRatio >= ratio) return a;
        int b = darker ? increase(bg, fg, ratio) : reduce(bg, fg, ratio);
        return aRatio > ratio(bgL, luminance(b)) ? a : b;
    }
    private static int reduce(int bg, int fg, double ratio) {
        int r = fg >> 16 & 255, g = fg >> 8 & 255, b = fg & 255;
        double bgL = luminance(bg);
        while (ratio(luminance(r << 16 | g << 8 | b), bgL) < ratio && (r > 0 || g > 0 || b > 0)) {
            r -= (int)Math.ceil(r * 0.1); g -= (int)Math.ceil(g * 0.1); b -= (int)Math.ceil(b * 0.1);
        }
        return r << 16 | g << 8 | b;
    }
    private static int increase(int bg, int fg, double ratio) {
        int r = fg >> 16 & 255, g = fg >> 8 & 255, b = fg & 255;
        double bgL = luminance(bg);
        while (ratio(luminance(r << 16 | g << 8 | b), bgL) < ratio && (r < 255 || g < 255 || b < 255)) {
            r = Math.min(255, r + (int)Math.ceil((255 - r) * 0.1));
            g = Math.min(255, g + (int)Math.ceil((255 - g) * 0.1));
            b = Math.min(255, b + (int)Math.ceil((255 - b) * 0.1));
        }
        return r << 16 | g << 8 | b;
    }
}
