import json,sys,glob,os
sys.path.insert(0,os.path.dirname(os.path.abspath(__file__)))
from contrast import hx,cr,blend
# Usage: themes.py <gpui-component checkout>/themes  [default-colors.json]
# default-colors.json lives at crates/ui/src/theme/ in the gpui-component checkout.
pal=json.load(open(sys.argv[2] if len(sys.argv)>2 else os.path.join(sys.argv[1],'..','crates','ui','src','theme','default-colors.json')))
def res(v,bg=None):
    if v is None: return None
    if v.startswith('#'):
        h=v.lstrip('#')
        rgb=hx(h[:6])
        if len(h)==8 and bg is not None: rgb=blend(rgb,bg,int(h[6:],16)/255)
        return rgb
    if v=='white': return (1,1,1)
    if v=='black': return (0,0,0)
    if '-' in v:
        n,s=v.rsplit('-',1)
        for x in pal.get(n,[]):
            if str(x['scale'])==s: return hx(x['hex'])
    return None
rows=[]
for f in sorted(glob.glob(sys.argv[1]+'/*.json')):
    d=json.load(open(f))
    for t in d['themes']:
        c=t.get('colors',{})
        bg=res(c.get('background'))
        if bg is None: continue
        g=lambda k,b=bg: res(c.get(k),b)
        fg=g('foreground'); mf=g('muted.foreground'); mb=g('muted.background'); ab=g('accent.background'); af=g('accent.foreground'); sc=g('success.background'); dg=g('danger.background')
        def r(a,b): return f"{cr(a,b):5.2f}" if a and b else "  -  "
        rows.append((t['name'],r(fg,bg),r(mf,bg),r(mf,mb),r(mf,ab),r(sc,bg),r(dg,bg), r(ab,mb)))
print(f"{'theme':28s} fg/bg  muted/bg muted/mutedbg muted/accentbg success/bg danger/bg accentbg-vs-mutedbg")
for x in rows: print(f"{x[0][:28]:28s} "+"  ".join(x[1:]))
