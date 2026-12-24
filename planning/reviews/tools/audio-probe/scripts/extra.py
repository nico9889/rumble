"""usage: extra.py DATA_DIR PROBE -- AGC start gain, NS convergence, RNNoise behind the echo canceller's high-pass filter."""
import sys,subprocess; import numpy as np
sys.path.insert(0,__file__.rsplit('/',1)[0]); import analyse as A
D,P=sys.argv[1:3]; A.D=D
for s in('speech_26','speech_40','mouse_18'):
    t,l=A.load(s); g=A.gate(A.sig20(t,'high')); g.astype('u1').tofile(f'{D}/m.u8')
    for i in(15,6,0):
        subprocess.run([P,'agc-start',str(i),f'{D}/streams/{s}.raw',f'{D}/m.u8',f'{D}/o.f32'],check=True)
        r=np.fromfile(f'{D}/o.f32','<f4').reshape(-1,3); o=np.repeat(g,2)[:len(r)]; k=np.where(o&(r[:,0]>-60))[0]; gn=(r[:,1]-r[:,0])[k]
        print(s,'initial gain',i,'gain at open-speech second 0.2 1 2 4 8 30:',' '.join('%.1f'%np.median(gn[int(x*100)-10:int(x*100)+10]) for x in(.2,1,2,4,8,30) if x*100+10<len(gn)))
t,_=A.load('room_50'); print('NS high on -50 dBFS noise after 0.1 .25 .5 1 2 4 10 s:',[round(float(np.median(t[int(x*100)-8:int(x*100)+8,12])),1) for x in(.1,.25,.5,1,2,4,10)])
t,_=A.load('tone1k_40'); print('1 kHz tone raw/ns-high/rnn level',np.median(t[2000:,[0,12,20]],0),'p20',np.median(t[2000:,28]))
print('RNNoise fed with the high-passed signal behind the echo canceller')
for s in('room_50','mouse_18_noise50','mouse_6','mouse_18','key_6','tap_18','knock_18','typing_loud','speech_26_fan10'):
    subprocess.run([P,'dump','aec',f'{D}/streams/{s}.raw',f'{D}/h.raw'],check=True,stdout=subprocess.DEVNULL); subprocess.run([P,'trace',f'{D}/h.raw',f'{D}/h.f32'],check=True)
    h=np.fromfile(f'{D}/h.f32','<f4').reshape(-1,A.NC); t,l=A.load(s)
    g=A.gate(A.sig20(h,'rnn'),on=.8,off=.5,n=2,pre=2); out=['rnn open%% %.1f (without high-pass %.1f)'%(100*g[200:].mean(),100*A.gate(A.sig20(t,'rnn'),on=.8,off=.5,n=2,pre=2)[200:].mean()),'level raw %.1f rnn %.1f'%(np.median(t[400:,0]),np.median(h[400:,20]))]
    if l.get('events'):
        w=[(t[int(a*100):int(a*100)+30,1].max(),h[int(a*100):int(a*100)+30,21].max()) for a,b in l['events']]; out.append('click peak drop %.1f'%np.median([x-y for x,y in w]))
    print(s,*out,sep=' | ',flush=True)
