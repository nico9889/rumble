"""RNNoise in the chain: usage: chains.py DATA_DIR PROBE [analyse]. Makes the streams, runs `PROBE chains`, compares. A few minutes."""
import sys,os,json,glob,runpy,subprocess
from concurrent.futures import ThreadPoolExecutor
import numpy as np
from scipy.signal import correlate
D,P=sys.argv[1:3]; S=f'{D}/streams'; T=f'{D}/chains'; H=os.path.dirname(os.path.abspath(__file__)); os.makedirs(T,exist_ok=True); FS=48000
def generate():
    sys.argv=['gen',D,S]; g=runpy.run_path(f'{H}/gen.py'); g2=runpy.run_path(f'{H}/gen2.py')
    x,l=g['speech'](-26,g['room'],-65); m=np.array(l['mask'],bool); rng=np.random.default_rng(3)
    # The hiss of an amplifier: between white and pink.
    n=14*FS; f=np.fft.rfftfreq(n,1/FS); h=np.fft.irfft((rng.normal(size=len(f))+1j*rng.normal(size=len(f)))/np.maximum(f,40)**.25,n); h/=h.std()
    for v in(60,50,45): g['save'](f'hiss_{v}',h*10**(-v/20),{})
    # A noise in the middle of speech about every 1.5 s, always at the same places.
    at=[]; i=0
    while i<len(m)-40:
        if m[i:i+20].all(): at.append(i*480); i+=150
        else: i+=1
    g['save']('during_none',x,l)
    for k,ev in {'mouse':g['ev']['mouse'],'key':g['ev']['key'],'tap':g['ev']['tap'],'knock':g2['ev']['knock']}.items():
        y=x.copy()
        for n,a in enumerate(at):
            e=ev[n%len(ev)][:len(y)-a]; y[a:a+len(e)]+=e*10**(-12/20)
        g['save'](f'during_{k}',y,{**l,'at':at})
STR=[f'{f}_{v}' for f in('mouse','key','tap','thud','knock') for v in(6,18,30)]+['hiss_60','hiss_50','hiss_45','typing_real','typing_loud','room_50','fan_45','speech_26','speech_40','speech_26_fan10','speech_26_mouse','speech_26_key']+[f'during_{k}' for k in('none','mouse','key','tap','knock')]
CH=['in','aec','high','rnn','low+rnn','both','low','high+rnn']
NC=3*len(CH)+1
if sys.argv[3:]!=['analyse']:
    generate()
    with ThreadPoolExecutor(4) as ex: list(ex.map(lambda n:subprocess.run([P,'chains',f'{S}/{n}.raw',f'{T}/{n}'],check=True),sorted(STR,key=lambda n:-os.path.getsize(f'{S}/{n}.raw'))))
sys.path.insert(0,H); sys.argv=['analyse',D]; import analyse as A
R={n:np.fromfile(f'{T}/{n}.f32','<f4').reshape(-1,NC) for n in STR}; L={n:json.load(open(f'{S}/{n}.json')) for n in STR}
A.load=lambda n:(R[n],L[n])
col=lambda c,q:CH.index(c)*3+q
def p20(n,c): p=R[n][:,NC-1 if c=='own' else col(c,2)]; m=len(p)//2; return p[:2*m].reshape(m,2).max(1)
wav=lambda n,c:np.fromfile(f'{T}/{n}.{c}.raw','<i2').astype(float)
print('== peak of a noise alone, dB lower than at the input (median)'); print('stream',*CH[1:],sep=' | ')
for n in STR[:15]:
    q=[]
    for c in CH[1:]: q.append(np.median([R[n][int(a*100):int(a*100)+30,1].max()-R[n][int(a*100):int(a*100)+34,col(c,1)].max() for a,_ in L[n]['events']]))
    print(n,*['%.1f'%v for v in q],sep=' | ')
print('== steady noise, rms in the 2nd, 4th, 9th and 13th second'); 
for n in('room_50','fan_45','hiss_60','hiss_50','hiss_45'): print(n,*['%s '%c+' '.join('%.0f'%(10*np.log10(np.mean(10**(R[n][a*100:a*100+100,col(c,0)]/10)))) for a in(1,3,8,12)) for c in CH],sep=' | ')
def lag(a,b):
    k=slice(FS*10,FS*14); r=correlate(b[k],a[k],'full',method='fft'); return int(np.argmax(np.abs(r)))-(len(a[k])-1)
def sisdr(ref,x,mask):
    d=lag(ref,x); n=min(len(ref),len(x)-max(d,0)); y=x[max(d,0):][:n]; r=ref[max(-d,0):][:n]; n=min(len(y),len(r)); y,r=y[:n],r[:n]
    m=np.repeat(mask,480)[:n]; y,r=y[:len(m)][m],r[:len(m)][m]; t=(y@r)/(r@r)*r; return 10*np.log10((t@t)/((y-t)@(y-t))),d/48
print('== speech against the clean one after echo cancellation: SI-SDR dB (delay ms); frames lowered by more than 6 and 12 dB')
for n in('speech_26','speech_40','speech_26_fan10'):
    m=np.array(L[n]['mask'],bool); ref=wav('speech_26','aec')
    for c in CH[1:]:
        s,d=sisdr(wav(n,'aec') if n=='speech_40' else ref,wav(n,c),m); a=R[n][:,3]; y=R[n][:,col(c,0)]; k=int(round(max(d,0)/10)); y=np.roll(y,-k); j=m[:len(a)]; q=(a[:len(j)]-y[:len(j)])[j]
        print(n,c,'%.1f (%.1f)'%(s,d),'>6dB %.1f%% >12dB %.1f%%'%(100*(q>6).mean(),100*(q>12).mean()),sep=' | ')
print('== noise DURING speech (peak -12 dBFS): what is left of it, dB against the noise at the input, median / worst tenth')
for k in('mouse','key','tap','knock'):
    q=[]
    di=wav(f'during_{k}','in')-wav('during_none','in')
    for c in CH[1:]:
        do=wav(f'during_{k}',c)-wav('during_none',c); e=[]
        for a in L[f'during_{k}']['at']:
            e.append(10*np.log10((do[a:a+FS//5]**2).sum()/max(1,(di[a:a+FS//5]**2).sum())))
        q.append('%s %.1f / %.1f'%(c,np.median(e),np.percentile(e,90)))
    print(k,*q,sep=' | ')
G=[('now: high .5','high',{}),('aec .5','aec',{}),('low .5','low',{}),('low .8/.5','low',dict(on=.8,off=.5)),('high .8/.5','high',dict(on=.8,off=.5)),('aec .8/.5','aec',dict(on=.8,off=.5)),('aec .8/.5 1f p1','aec',dict(on=.8,off=.5,pre=1)),('aec .8/.5 2f p2','aec',dict(on=.8,off=.5,n=2,pre=2)),
 ('rnn .5','rnn',{}),('rnn .8/.5','rnn',dict(on=.8,off=.5)),('rnn .8/.5 1f p1','rnn',dict(on=.8,off=.5,pre=1)),('rnn .8/.5 2f p2','rnn',dict(on=.8,off=.5,n=2,pre=2)),('both .8/.5 2f p2','both',dict(on=.8,off=.5,n=2,pre=2)),('own .5','own',{}),('own .8/.5 2f p2','own',dict(on=.8,off=.5,n=2,pre=2))]
print('== gates: % of noises that open, at -6/-18/-30; typing open %; then speech 26, 40, fan10: start cut med/p90 ms, lost %, missed, false open %')
for name,c,g in G:
    o={n:A.gate(p20(n,c),**g) for n in STR}
    r=['/'.join('%.0f'%A.clicks(f'{f}_{v}',o[f'{f}_{v}'])[0] for v in(6,18,30)) for f in('mouse','key','tap','thud','knock')]
    r+=['%.1f/%.1f'%tuple(100*o[n][200:].mean() for n in('typing_real','typing_loud'))]
    for n in('speech_26','speech_40','speech_26_fan10'):
        q=A.speech(n,o[n]); r.append('%.0f/%.0f %.1f %d f%.1f'%(q['onset_med'],q['onset_p90'],q['lost'],q['missed'],q['false_open']))
    print(name,*r,sep=' | ')
