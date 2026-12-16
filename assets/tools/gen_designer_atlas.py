"""Build assets/designer_icons.atlas for the Rust Configurator skin.

Sources (real 1C 8.3):
  * vm_agent_a_cfg1.png  - real Configurator (1024x768) on the measurement VM:
    toolbar icons, panel buttons, tree expanders and tree icons are cropped
    pixel-for-pixel from it (they sit on the exact cream/white 1C background).
  * ico_configt_dll_g101_16.png - 16x16 Configurator application icon extracted
    from configt.dll RT_GROUP_ICON 101 (kept with its alpha channel).
"""
import os, struct, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from pngread import read_png

EV = r'C:\Users\victor\Desktop\Projects\1c\rea-1c\evidence'
WORK = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
VMA = os.path.join(EV, 'vm_agent_a_cfg1.png')
APPICON = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'configt_g101_16.png')

# name, search window (x0,y0,x1,y1), bg color, alpha_mode
# bg colors: 'cream' = (245,242,221), 'white' = (255,255,255), 'gray' = (204,204,204)
CREAM = (245, 242, 221)
WHITE = (255, 255, 255)
GRAY = (204, 204, 204)

SPRITES = [
    # toolbar row 1
    ('tb_new',            (10, 48, 30, 70), CREAM),
    ('tb_open',           (33, 48, 53, 70), CREAM),
    ('tb_save',           (55, 48, 75, 70), CREAM),
    ('tb_cut',            (84, 48, 104, 70), CREAM),
    ('tb_copy',           (106, 48, 126, 70), CREAM),
    ('tb_paste',          (129, 48, 149, 70), CREAM),
    ('tb_print',          (158, 48, 178, 70), CREAM),
    ('tb_print_preview',  (180, 48, 200, 70), CREAM),
    ('tb_undo',           (210, 50, 229, 67), CREAM),
    ('tb_redo',           (231, 50, 250, 67), CREAM),
    ('tb_find',           (259, 48, 279, 70), CREAM),
    ('tb_find_next',      (283, 50, 303, 68), CREAM),
    ('tb_find_prev',      (456, 50, 476, 68), CREAM),
    ('tb_find_next2',     (479, 50, 499, 68), CREAM),
    ('tb_windows',        (508, 50, 527, 68), CREAM),
    ('tb_person',         (535, 48, 555, 70), CREAM),
    ('tb_question',       (558, 48, 578, 70), CREAM),
    ('tb_doc_list',       (581, 50, 599, 68), CREAM),
    ('tb_info',           (604, 48, 624, 70), CREAM),
    # toolbar row 2
    ('tb2_diagram',       (10, 75, 30, 96), CREAM),
    ('tb2_doc_x',         (34, 75, 54, 96), CREAM),
    ('tb2_db',            (60, 75, 81, 96), CREAM),
    ('tb2_table',         (84, 76, 103, 94), CREAM),
    ('tb2_run',           (111, 75, 132, 96), CREAM),
    # tree panel chrome
    ('panel_close',       (232, 99, 249, 116), GRAY),
    ('act_dropdown',      (55, 124, 64, 131), CREAM),
    ('act_plus',          (68, 118, 87, 137), CREAM),
    ('act_pencil',        (93, 120, 109, 136), CREAM),
    ('act_copy',          (115, 119, 134, 137), CREAM),
    ('act_delete',        (139, 121, 154, 136), CREAM),
    ('act_up',            (161, 120, 178, 136), CREAM),
    ('act_down',          (184, 120, 201, 136), CREAM),
    ('act_list',          (207, 119, 225, 137), CREAM),
    ('search_clear',      (234, 144, 247, 156), WHITE),
    # expanders (9x9 circles with + / -)
    ('exp_plus',          (6, 184, 19, 197), WHITE),
    ('exp_minus',         (6, 222, 19, 235), WHITE),
    # tree icons
    ('ic_root',           (4, 162, 23, 180), WHITE),
    ('ic_common',         (22, 181, 41, 200), WHITE),
    ('ic_constants',      (22, 200, 41, 219), WHITE),
    ('ic_catalog',        (22, 219, 41, 238), WHITE),
    ('ic_obj_catalog',    (41, 238, 59, 257), WHITE),
    ('ic_attr',           (59, 257, 78, 276), WHITE),
    ('ic_tabs',           (59, 276, 78, 295), WHITE),
    ('ic_forms',          (59, 295, 78, 314), WHITE),
    ('ic_commands',       (59, 314, 78, 333), WHITE),
    ('ic_templates',      (59, 333, 78, 352), WHITE),
    ('ic_documents',      (22, 352, 41, 371), WHITE),
    ('ic_numerators',     (41, 370, 60, 389), WHITE),
    ('ic_sequences',      (41, 389, 60, 409), WHITE),
    ('ic_obj_document',   (41, 409, 59, 428), WHITE),
    ('ic_journals',       (22, 523, 41, 541), WHITE),
    ('ic_enums',          (22, 541, 41, 561), WHITE),
    ('ic_reports',        (22, 561, 41, 579), WHITE),
    ('ic_dataprocs',      (22, 579, 41, 600), WHITE),
    ('ic_charts_char',    (22, 600, 41, 619), WHITE),
    ('ic_accounts',       (22, 619, 41, 639), WHITE),
    ('ic_calc_types',     (22, 639, 41, 657), WHITE),
    ('ic_info_regs',      (22, 657, 41, 676), WHITE),
    ('ic_accum_regs',     (22, 675, 41, 695), WHITE),
]

def main():
    w, h, rows = read_png(VMA)
    def px(x, y):
        p = rows[y][x]
        return (p[0], p[1], p[2])
    sprites = []
    for name, (x0, y0, x1, y1), bg in SPRITES:
        xs = []; ys = []
        for y in range(y0, min(y1, h)):
            for x in range(x0, min(x1, w)):
                r, g, b = px(x, y)
                if abs(r - bg[0]) + abs(g - bg[1]) + abs(b - bg[2]) > 10:
                    xs.append(x); ys.append(y)
        assert xs, name
        # Some row backgrounds are subtly non-uniform (gradients in buttons):
        # keep the exact bounding box of the ink, with 1px transparent guard.
        rx0, rx1 = min(xs), max(xs)
        ry0, ry1 = min(ys), max(ys)
        sw, sh = rx1 - rx0 + 1, ry1 - ry0 + 1
        pix = []
        for y in range(ry0, ry1 + 1):
            for x in range(rx0, rx1 + 1):
                r, g, b = px(x, y)
                pix.append((r, g, b, 255))
        sprites.append({'name': name, 'src': (rx0, ry0, sw, sh), 'w': sw, 'h': sh, 'pix': pix})
    # app icon (RGBA)
    aw, ah, arows = read_png(APPICON)
    assert (aw, ah) == (16, 16), (aw, ah)
    pix = []
    for y in range(16):
        for x in range(16):
            r, g, b, a = arows[y][x]
            pix.append((r, g, b, a))
    sprites.append({'name': 'app_icon', 'src': (0, 0, 16, 16), 'w': 16, 'h': 16, 'pix': pix})
    # small pin glyph in the panel header (x~222..231, y~101..111)
    px0, py0, px1, py1 = 221, 100, 234, 114
    pix = []
    for y in range(py0, py1):
        for x in range(px0, px1):
            r, g, b = px(x, y)
            pix.append((r, g, b, 255))
    sprites.append({'name': 'panel_pin', 'src': (px0, py0, px1 - px0, py1 - py0), 'w': px1 - px0, 'h': py1 - py0, 'pix': pix})
    # 8x8 opaque white block used for crisp, tinted flat fills (1C's hard
    # pixel edges; egui's own rect AA feathers 1px edges at 0.5px).
    pix = [(255, 255, 255, 255)] * 64
    sprites.append({'name': 'px_white', 'src': (0, 0, 8, 8), 'w': 8, 'h': 8, 'pix': pix})

    # pack into a 256-wide atlas, 1px gap
    AW = 256
    cx = 0; cy = 0; rowh = 0
    for s in sprites:
        if cx + s['w'] > AW:
            cx = 0; cy += rowh + 1; rowh = 0
        s['ax'] = cx; s['ay'] = cy
        cx += s['w'] + 1
        rowh = max(rowh, s['h'])
    AH = cy + rowh
    AH = (AH + 3) & ~3
    atlas = [(0, 0, 0, 0)] * (AW * AH)
    for s in sprites:
        for j in range(s['h']):
            for i in range(s['w']):
                atlas[(s['ay'] + j) * AW + (s['ax'] + i)] = s['pix'][j * s['w'] + i]
    out_bin = os.path.join(WORK, 'assets', 'designer_icons.atlas')
    os.makedirs(os.path.dirname(out_bin), exist_ok=True)
    with open(out_bin, 'wb') as f:
        f.write(b'DSGN')
        f.write(struct.pack('<HH', AW, AH))
        # unused padding bytes to 12-byte header
        f.write(b'\0\0\0\0')
        for (r, g, b, a) in atlas:
            f.write(bytes((r, g, b, a)))
    print('atlas %dx%d -> %s (%d bytes)' % (AW, AH, out_bin, os.path.getsize(out_bin)))
    print('// generated sprite table: (name, src_x, src_y, w, h, atlas_x, atlas_y)')
    for s in sprites:
        print("    ('%s', %d, %d, %d, %d, %d, %d)," % (s['name'], s['src'][0], s['src'][1], s['w'], s['h'], s['ax'], s['ay']))
    # also persist preview png
    out_png = os.path.join(WORK, 'target', 'designer_atlas_preview.png')
    from pngread import save_png
    save_png(out_png, AW, AH, [[atlas[y * AW + x] for x in range(AW)] for y in range(AH)])

if __name__ == '__main__':
    main()
