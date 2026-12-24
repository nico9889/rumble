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
ev={'mouse':[], 'key':[]}
for p in sorted(glob.glob(f'{D}/esc50/wav/*.wav')):
    c={'mouse_click':'mouse','keyboard_typing':'key'}[meta[os.path.basename(p)]]; ev[c]+=events(rd(p))
# synthetic: dry click (1-6 kHz ring, 3 ms), touchpad tap (90-260 Hz thud, 12-25 ms, + weak 2-5 kHz tick)
t=np.arange(int(.12*FS))/FS
ev['synclick']=[]; ev['tap']=[]
bp=lambda x,a,b:sosfilt(butter(2,[a,b],'band',fs=FS,output='sos'),x)
for i in range(30):
    y=bp(rng.normal(size=len(t)),rng.uniform(1000,2500),rng.uniform(5000,9000))*np.exp(-t/rng.uniform(.0015,.005)); ev['synclick'].append(y/np.abs(y).max())
    f=rng.uniform(90,260); th=np.sin(2*np.pi*f*t)*np.exp(-t/rng.uniform(.012,.025))*(1-np.exp(-t/.001)); tk=bp(rng.normal(size=len(t)),2000,5000)*np.exp(-t/.002)
    y=th/np.abs(th).max()+rng.uniform(.05,.4)*tk/np.abs(tk).max(); ev['tap'].append(y/np.abs(y).max())
for k in ev: print(k,len(ev[k]),'events, median length ms',np.median([len(e) for e in ev[k]])/48)
def impulses(evs,peak,step=2.0,lead=4.0,noise=-65):
    n=int((lead+step*len(evs)+1)*FS); x=pink(n)*db(noise); lab=[]
    for i,e in enumerate(evs):
        a=int((lead+i*step+rng.uniform(0,.02))*FS); x[a:a+len(e)]+=e*db(peak); lab.append([a/FS,(a+len(e))/FS])
    return x,{'events':lab}
for k in ev:
    for pk in (-6,-18,-30,-42): save(f'{k}_{-pk}',*impulses(ev[k],pk))
def active(x):
    n=FS//100; m=len(x)//n; e=np.sqrt(np.mean(x[:m*n].reshape(m,n)**2,1)); return e,e>e.max()*db(-30)
sp=[rd(p) for p in sorted(glob.glob(f'{D}/snsd/wav/clean_test_*.wav'))]; sp.append(rd(f'{D}/dfn/wav/clean_freesound_33711.wav'))
def speech(level,noise,nl,clicks=None,gap=1.5,cpk=-24):
    parts=[];lab=[];cl=[];mask=[];pos=int(4*FS); n=pos+sum(len(s)+int(gap*FS) for s in sp)+FS
    x=np.zeros(n); r=np.zeros(n)
    for i,s in enumerate(sp):
        s=s[:12*FS]; e,a=active(s); y=s*db(level)/np.sqrt(np.mean(e[a]**2)); x[pos:pos+len(y)]+=y; r[pos:pos+len(y)]+=y; lab.append([pos/FS,(pos+len(y))/FS])
        if clicks: 
            c=clicks[i%len(clicks)]; q=pos+len(y)+int(.75*FS); x[q:q+len(c)]+=c*db(cpk); cl.append([q/FS,(q+len(c))/FS])
        pos+=len(y)+int(gap*FS)
    N=np.resize(noise,n); N=N/np.sqrt(np.mean(N**2))*db(nl); x+=N
    n10=FS//100; m=n//n10; e=np.sqrt(np.mean(r[:m*n10].reshape(m,n10)**2,1)); mask=(e>db(level-25)).astype(int).tolist()
    return x[:pos],{'speech':lab,'events':cl,'mask':mask[:pos//n10]}
room=pink(60*FS); fan=np.concatenate([rd(p) for p in sorted(glob.glob(f'{D}/snsd/wav/noise_test_AirConditioner_*.wav'))])
save('speech_26',*speech(-26,room,-65)); save('speech_40',*speech(-40,room,-65)); save('speech_26_fan',*speech(-26,fan,-45)); save('speech_26_fan10',*speech(-26,fan,-36))
save('speech_26_mouse',*speech(-26,room,-65,ev['mouse'])); save('speech_26_key',*speech(-26,room,-65,ev['key'])); save('speech_40_mouse',*speech(-40,room,-65,ev['mouse']))
save('fan_45',np.resize(fan,40*FS)/np.sqrt(np.mean(fan**2))*db(-45),{}); save('room_50',pink(40*FS)*db(-50),{})
ty=[]
for p in sorted(glob.glob(f'{D}/snsd/wav/noise_*Typing*.wav'))+[p for p in sorted(glob.glob(f'{D}/esc50/wav/*-32.wav'))]:
    y=rd(p)[:8*FS]; ty.append(y/np.abs(y).max()*db(-20))
x=np.concatenate([np.zeros(4*FS)]+ty); save('typing_real',x+pink(len(x))*db(-65),{'typing_from':4.0})
