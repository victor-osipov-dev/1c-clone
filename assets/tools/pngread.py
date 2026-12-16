import struct, zlib

def read_png(path):
    b = open(path, 'rb').read()
    assert b[:8] == b'\x89PNG\r\n\x1a\n', 'not png'
    p = 8
    idat = b''
    w = h = bit = ct = None
    plte = None
    trns = None
    while p < len(b):
        ln = struct.unpack_from('>I', b, p)[0]
        typ = b[p+4:p+8]
        data = b[p+8:p+8+ln]
        if typ == b'IHDR':
            w, h, bit, ct, _, _, ilace = struct.unpack('>IIBBBBB', data)
            assert ilace == 0, 'interlaced not supported'
        elif typ == b'IDAT':
            idat += data
        elif typ == b'PLTE':
            plte = data
        elif typ == b'tRNS':
            trns = data
        elif typ == b'IEND':
            break
        p += 12 + ln
    raw = zlib.decompress(idat)
    ch = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[ct]
    if bit == 16:
        ch_bytes = 2
    else:
        ch_bytes = 1
    bpp_bits = ch * bit
    assert bit in (8, 16), 'bit depth %s unsupported' % bit
    bpp = ch * (bit // 8)
    stride = w * bpp
    rows = []
    prev = bytearray(stride)
    q = 0
    for y in range(h):
        f = raw[q]; q += 1
        line = bytearray(raw[q:q+stride]); q += stride
        if f == 1:
            for i in range(bpp, stride):
                line[i] = (line[i] + line[i-bpp]) & 255
        elif f == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 255
        elif f == 3:
            for i in range(stride):
                a = line[i-bpp] if i >= bpp else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 255
        elif f == 4:
            for i in range(stride):
                a = line[i-bpp] if i >= bpp else 0
                bb = prev[i]
                c = prev[i-bpp] if i >= bpp else 0
                pa = abs(bb - c); pb = abs(a - c); pc = abs(a + bb - 2*c)
                pr = a if (pa <= pb and pa <= pc) else (bb if pb <= pc else c)
                line[i] = (line[i] + pr) & 255
        rows.append(line)
        prev = line
    # convert to RGBA list of lists
    out = []
    for y in range(h):
        line = rows[y]
        rowa = []
        for x in range(w):
            if bit == 16:
                vals = [line[(x*ch+k)*2] for k in range(ch)]
            else:
                vals = [line[x*ch+k] for k in range(ch)]
            if ct == 6:
                r, g, b, a = vals[:4]
            elif ct == 2:
                r, g, b = vals; a = 255
            elif ct == 0:
                r = g = b = vals[0]; a = 255
            elif ct == 4:
                r = g = b = vals[0]; a = vals[1]
            elif ct == 3:
                idx = vals[0]
                r, g, b = plte[idx*3], plte[idx*3+1], plte[idx*3+2]
                a = trns[idx] if trns and idx < len(trns) else 255
            rowa.append((r, g, b, a))
        out.append(rowa)
    return w, h, out

def save_png(path, w, h, rows):
    """rows: list of list of (r,g,b,a) tuples."""
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for (r, g, b, a) in rows[y]:
            raw += bytes((r & 255, g & 255, b & 255, a & 255))
    def chunk(typ, data):
        c = struct.pack('>I', len(data)) + typ + data
        c += struct.pack('>I', zlib.crc32(typ + data) & 0xffffffff)
        return c
    ihdr = struct.pack('>IIBBBBB', w, h, 8, 6, 0, 0, 0)
    open(path, 'wb').write(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', ihdr) + chunk(b'IDAT', zlib.compress(bytes(raw), 9)) + chunk(b'IEND', b''))
