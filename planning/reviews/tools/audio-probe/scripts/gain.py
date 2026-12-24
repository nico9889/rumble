"""usage: gain.py DATA_DIR PROBE  -- level of clicks and speech after the AGC, gated (transmission) and not gated (echo test)."""
import sys,subprocess
import numpy as np
sys.argv=[sys.argv[0]]+sys.argv[1:]; D,P=sys.argv[1:3]
sys.path.insert(0,__file__.rsplit('/',1)[0]); import analyse as A
def run(n,mask,db=50,den='webrtc'):
    m=f'{D}/m.u8'; mask.astype('u1').tofile(m); subprocess.run([P,'gain',str(db),den,f'{D}/streams/{n}.raw',m,f'{D}/o.raw'],check=True)
    return np.fromfile(f'{D}/o.raw','<i2').astype(float)
db=lambda v:20*np.log10(max(v,.3)/32768)
def rep(n,o,t,l,label):
    k=o.reshape(-1,480); pk=np.abs(k).max(1); ev=[]
    for a,b in l['events']:
        i=int(a*100); w=slice(i,i+20)
        if pk[w].max()>0: ev.append((t[w,1].max(),t[w,13].max(),db(pk[w].max())))
    e=np.median(ev,0) if ev else [np.nan]*3; s=''
    if 'mask' in l:
        m=np.array(l['mask'])[:len(k)].astype(bool)&(pk[:len(l['mask'])]>0); r=np.sqrt((k[:len(m)]**2).mean(1)); g=lambda x:20*np.log10(np.sqrt((x**2).mean())/32768)
        s='speech rms raw %.1f ns %.1f out %.1f'%(10*np.log10((10**(t[:len(m)][m,0]/10)).mean()),10*np.log10((10**(t[:len(m)][m,12]/10)).mean()),g(r[m]))
    print(f'{n:16} {label:22} clicks sent {len(ev)}/{len(l["events"])} peak raw %.1f ns %.1f out %.1f dBFS '%tuple(e),s,flush=True)
for n in ['mouse_18','mouse_30','key_18','tap_18','speech_26_mouse','speech_40_mouse']:
    t,l=A.load(n); g=A.gate(A.sig20(t,'high')); one=np.ones(len(g))
    rep(n,run(n,g),t,l,'gated AGC50'); rep(n,run(n,one),t,l,'echo test (no gate)')
    if n.startswith('speech'): rep(n,run(n,g,20),t,l,'gated AGC20')
