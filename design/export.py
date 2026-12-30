"""Run with Python 3.13 after pip install Pillow==13.0.0 resvg-py==0.6.0 numpy==2.6.0"""
import io, os, sys, struct, re
from pathlib import Path
from functools import lru_cache
os.chdir(Path(__file__).resolve().parent)
sys.path.insert(0,'.deps')
import numpy as np
import resvg_py
from PIL import Image,ImageDraw,ImageFont

expected={}
def save(im,name,wh,clear=False):
    p=Path(name)
    p.parent.mkdir(exist_ok=True,parents=True)
    im.save(p)
    expected[p]=(wh,clear)

def small(n,mode):
    s=Path('nightport-small.svg').read_text()
    end={'mac':.40234,'win':.46,'flat':.45}[mode]*n
    scale=end/13
    def snap(x):
        if n<=24:
            # Match the top and bottom stroke widths to the sides.
            half=round(11*scale)
            thick=2 if n>=20 else 1
            height=round(7*scale)
            grid={5:-half,7:-half+thick,25:half-thick,27:half,
                  9:-height,11:-height+thick,21:height-thick,23:height}
            if x in grid:
                return n//2+grid[x]
        return round(n/2+(x-16)*scale)
    def path(m):
        return 'd="'+re.sub(r'\d+',lambda z:str(snap(int(z[0]))),m[1])+'"'
    # One whole pixel on either side of the opening, even at 16 px.
    s=s.replace('0 0 32 32',f'0 0 {n} {n}')
    s=s.replace('stdDeviation="1"',f'stdDeviation="{scale}"')
    s=s.split('<rect')[0]+'<g>'+s.split('<g>')[1]
    s=re.sub(r'd="(M [^"]+)"',path,s)
    s=re.sub('<ellipse [^>]+/>',f'<ellipse cx="{n/2}" cy="{n/2}" rx="{12*scale}" ry="{11*scale}" fill="url(#ambient)"/>',s)
    if n<=24:
        s=s.split('fill="url(#face)"/>')[0]+'fill="url(#face)"/></g></svg>'
    if mode=='flat':
        bg=f'<rect width="{n}" height="{n}" fill="#151214"/>'
    else:
        bg=''
        for inset,color in [(0,'rim'),(.72,'tile')]:
            x=n/2-end+inset
            bg+=f'<rect x="{x}" y="{x}" width="{n-2*x}" height="{n-2*x}" rx="{6*scale-inset}" fill="url(#{color})"/>'
    return s.replace('<g>',bg+'<g>')

@lru_cache(None)
def render(n,mode='mac'):
    if n<=36:
        s=small(n,mode)
    else:
        s=Path('nightport-medium.svg' if n<96 else 'nightport.svg').read_text()
        if mode=='flat':
            s=re.sub('<rect [^>]+/>','<rect x="-32" y="-32" width="1088" height="1088" fill="#151214"/>',s)
        if mode!='mac':
            span=824/(.92 if mode=='win' else .88)
            s=s.replace('0 0 1024 1024',f'{512-span/2} {512-span/2} {span} {span}')
    side=n* (8 if n<=64 else 3 if n<=256 else 2)
    data=resvg_py.svg_to_bytes(svg_string=s,width=side,height=side)
    im=Image.open(io.BytesIO(data)).convert('RGBA').resize((n,n),Image.Resampling.LANCZOS)
    if mode!='flat':
        alpha=im.getchannel('A')
        im.putalpha(alpha.point(lambda v: 0 if v<5 else v))
    if n>=128:
        a=np.array(im)
        noise=np.random.default_rng(42).normal(0,.82,(n,n,1)).round()
        a[:,:,:3]=np.clip(a[:,:,:3]+noise*(a[:,:,3:]==255),0,255)
        im=Image.fromarray(a)
    return im

def export_heroes(render_rgba):
    """Render each banner independently. Apply seeded monochrome dither before encoding."""
    import random, zlib
    def chunk(tag,data):
        return struct.pack('>I',len(data))+tag+data+struct.pack('>I',zlib.crc32(tag+data))
    svg=Path('nightport-hero.svg').read_text(encoding='utf-8')
    for w,h in [(1920,1080),(3840,2160)]:
        pixels=render_rgba(svg,w,h)
        assert len(pixels)==w*h*4 and pixels[3::4].count(255)==w*h
        rng=random.Random(42)
        raw=bytearray()
        for y in range(h):
            row=pixels[y*w*4:(y+1)*w*4]
            noise=rng.randbytes(w)
            rgb=bytearray(3*w)
            for i,v in enumerate(noise):
                delta=(v&3)+((v>>2)&3)-3
                for c in range(3):
                    rgb[3*i+c]=min(255,max(0,row[4*i+c]+delta))
            raw.append(0)
            raw.extend(rgb)
        header=struct.pack('>IIBBBBB',w,h,8,2,0,0,0)
        png=b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',header)+chunk(b'IDAT',zlib.compress(raw,4))+chunk(b'IEND',b'')
        path=Path(f'store/Nightport-hero-{w}x{h}.png')
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(png)
        expected[path]=((w,h),False)

def hero_pixels(svg,w,h):
    data=resvg_py.svg_to_bytes(svg_string=svg,width=w,height=h)
    return Image.open(io.BytesIO(data)).convert('RGBA').tobytes()

export_heroes(hero_pixels)

save(render(1024),'icon.png',(1024,1024),True)
for k in (16,32,128,256,512):
    for suffix,factor in [('',1),('@2x',2)]:
        n=k*factor
        save(render(n),f'macos/Nightport.iconset/icon_{k}x{k}{suffix}.png',(n,n),True)

sizes=[16,20,24,32,40,48,64,128,256]
directory=bytearray(struct.pack('<HHH',0,1,len(sizes)))
payload=bytearray()
for n in sizes:
    f=io.BytesIO()
    render(n,'win').save(f,'PNG')
    directory.extend(struct.pack('<BBBBHHII',n%256,n%256,0,0,1,32,len(f.getvalue()),6+16*len(sizes)+len(payload)))
    payload.extend(f.getvalue())
Path('icon.ico').write_bytes(directory+payload)

for scale in [100,125,150,200,400]:
    for label,w,h in [('Square44x44Logo',44,44),('Square150x150Logo',150,150),('Wide310x150Logo',310,150),('StoreLogo',50,50)]:
        w,h=[(v*scale+50)//100 for v in (w,h)]
        im=Image.new('RGB',(w,h),'#151214')
        im.paste(render(h,'flat'),((w-h)//2,0))
        save(im,f'msix/{label}.scale-{scale}.png',(w,h))
for n in (16,20,24,30,32,36,40,48,60,64,72,80,96,256):
    for suffix in ('','_altform-unplated','_altform-lightunplated'):
        save(render(n,'win' if suffix else 'flat'),f'msix/Square44x44Logo.targetsize-{n}{suffix}.png',(n,n),bool(suffix))
for n in (300,1080):
    save(render(n,'flat').convert('RGB'),f'store/Nightport-{n}x{n}.png',(n,n))
poster=Image.new('RGB',(720,1080),'#151214')
poster.paste(render(720,'flat'),(0,73))
font=ImageFont.truetype('Manrope.ttf',94)
font.set_variation_by_axes([650])
ImageDraw.Draw(poster).text((360,759),'Nightport',font=font,anchor='mm',fill='#ffe2a1')
save(poster,'store/Nightport-720x1080.png',poster.size)

sheet=Image.new('RGB',(824,814),'#f2f3f5')
draw=ImageDraw.Draw(sheet)
draw.rectangle((0,284,824,567),fill='#151517')
draw.rectangle((0,568,824,814),fill='#353537')
font=ImageFont.truetype('Manrope.ttf',15)
for n,x in [(256,152),(64,355),(48,452),(32,533),(24,609),(20,681),(16,753)]:
    im=render(n,'win')
    for y in [142,426]:
        sheet.paste(im,(x-n//2,y-n//2),im)
for n,x in [(16,110),(20,281),(24,468),(32,688)]:
    im=render(n,'win').resize((6*n,6*n),Image.Resampling.NEAREST)
    sheet.paste(im,(x-3*n,676-3*n),im)
    draw.text((x,791),f'{n} px  /  6x',font=font,fill='white',anchor='mm')
save(sheet,'sheet.png',(824,814))
for p,(wh,clear) in expected.items():
    im=Image.open(p).convert('RGBA')
    assert im.size==wh,p
    if clear:
        assert all(im.getpixel((x,y))[3]==0 for x in (0,wh[0]-1) for y in (0,wh[1]-1)),p
assert {p for p in Path('.').rglob('*.png') if not p.parts[0].startswith('.')}==set(expected)
ico=Image.open('icon.ico').ico
assert ico.sizes()=={(n,n) for n in sizes}
for n in sizes:
    a=np.asarray(ico.getimage((n,n)))
    assert np.array_equal(a,np.asarray(render(n,'win')))
    assert not a[[0,0,-1,-1],[0,-1,0,-1],3].any()
print(len(expected),'PNGs verified. ICO decoded and verified:',sizes)

