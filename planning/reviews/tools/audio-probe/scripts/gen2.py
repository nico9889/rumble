"""Builds the 48 kHz mono s16 test streams and labels. usage: gen.py DATA_DIR OUT_DIR"""
import sys,glob,json,os,wave,csv
import numpy as np
from scipy.signal import resample_poly,butter,sosfilt
D,O=sys.argv[1:3]; os.makedirs(O,exist_ok=True); FS=48000
rng=np.random.default_rng(7)
def rd(p):
    w=wave.open(p); x=np.frombuffer(w.readframes(w.getnframes()),'<i2').astype(float)/32768
    x=x.reshape(-1,w.getnchannels()).mean(1); r=w.getframerate()
    if r!=FS:
        g=np.gcd(r,FS); x=resample_poly(x,FS//g,r//g)
    return x
db=lambda v:10**(v/20)
def pink(n):
    f=np.fft.rfftfreq(n,1/FS); s=(rng.normal(size=len(f))+1j*rng.normal(size=len(f)))/np.sqrt(np.maximum(f,40)); x=np.fft.irfft(s,n); return x/np.sqrt(np.mean(x**2))
def events(x,gap=.18,iso=.25):
    n=int(FS/1000); m=len(x)//n; e=np.abs(x[:m*n]).reshape(m,n).max(1)
    e_pos=e[e>0]
    if len(e_pos)<100: return []
    pk=e.max(); fl=np.median(e_pos)
    if pk<db(30)*fl and (e>0).mean()>.5 or pk<.02: return []
    th=max(pk*db(-26),fl*db(12)); idx=np.where(e>th)[0]; out=[]; s=p=idx[0]
    grp=[]
    for i in idx[1:]:
        if i-p>gap*1000: grp.append((s,p)); s=i
        p=i
    grp.append((s,p))
    for k,(a,b) in enumerate(grp):
        if b-a>300: continue
        if k and a-grp[k-1][1]<iso*1000: continue
        if k+1<len(grp) and grp[k+1][0]-b<iso*1000: continue
        if a<12 or b+40>m: continue
        y=x[(a-8)*n:(b+40)*n].copy(); f=5*n; y[:f]*=np.linspace(0,1,f); y[-f:]*=np.linspace(1,0,f)
        if np.abs(y).max()<pk*db(-20): continue
        out.append(y/np.abs(y).max())
    return out[:3]
def save(name,x,lab):
    x=np.clip(np.round(x*32768),-32768,32767).astype('<i2'); x.tofile(f'{O}/{name}.raw'); json.dump(lab,open(f'{O}/{name}.json','w'))
    print(name,round(len(x)/FS,1),'s',len(lab.get('events',[])),'events','clipped',int((np.abs(x)>=32767).sum()))
meta={r['filename']:r['category'] for r in csv.DictReader(open(f'{D}/esc50/meta.csv'))}

# --- second set: gen2.py ---
ev={'knock':[]}
for p in sorted(glob.glob(f'{D}/esc50/knock/*.wav')): ev['knock']+=events(rd(p))
t=np.arange(int(.12*FS))/FS; ev['thud']=[]
bp=lambda x,a,b:sosfilt(butter(2,[a,b],'band',fs=FS,output='sos'),x)
for i in range(30):
    y=bp(rng.normal(size=len(t)),60,rng.uniform(250,600))*np.exp(-t/rng.uniform(.005,.012)); k=bp(rng.normal(size=len(t)),1500,5000)*np.exp(-t/.002)
    y=y/np.abs(y).max()+rng.uniform(.1,.6)*k/np.abs(k).max(); ev['thud'].append(y/np.abs(y).max())
def impulses(evs,peak,step=2.0,lead=4.0,noise=-65):
    n=int((lead+step*len(evs)+1)*FS); x=pink(n)*db(noise); lab=[]
    for i,e in enumerate(evs):
        a=int((lead+i*step+rng.uniform(0,.02))*FS); x[a:a+len(e)]+=e*db(peak); lab.append([a/FS,(a+len(e))/FS])
    return x,{'events':lab}
for k in ev:
    for pk in (-6,-18,-30,-42): save(f'{k}_{-pk}',*impulses(ev[k],pk))

for k in ev:
    print(k,len(ev[k]))
    for pk in (-6,-18,-30): save(f'{k}_{-pk}',*impulses(ev[k],pk))
ms=[]
for p in sorted(glob.glob(f'{D}/esc50/wav/*-31.wav')): ms+=events(rd(p))
for nl in (-50,-80): save(f'mouse_18_noise{-nl}',*impulses(ms,-18,noise=nl))
ty=[]
for p in sorted(glob.glob(f'{D}/snsd/wav/noise_*Typing*.wav'))+sorted(glob.glob(f'{D}/esc50/wav/*-32.wav')):
    y=rd(p)[:8*FS]; ty.append(y/np.abs(y).max()*db(-6))
x=np.concatenate([np.zeros(4*FS)]+ty); save('typing_loud',x+pink(len(x))*db(-65),{})
n=30*FS; tt=np.arange(n)/FS
save('tone1k_40',np.sin(2*np.pi*1000*tt)*db(-37)+pink(n)*db(-65),{}); save('hum_40',sum(np.sin(2*np.pi*50*h*tt)/h for h in range(1,8))*db(-40)+pink(n)*db(-65),{})
