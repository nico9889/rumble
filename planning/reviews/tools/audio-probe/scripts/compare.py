"""usage: compare.py DATA_DIR -- short list of candidates over all streams, and what each denoiser does to speech."""
import sys; import numpy as np
sys.path.insert(0,__file__.rsplit('/',1)[0]); import analyse as A
A.D=sys.argv[1]
G=[('NOW',dict(c='high')),
 ('A aec .5',dict(c='off')),('A aec .8/.5 2f p2',dict(c='off',on=.8,off=.5,n=2,pre=2)),('A aec .8/.5 3f p3',dict(c='off',on=.8,off=.5,n=3,pre=3)),('A aec .9/.5 2f p2',dict(c='off',on=.9,off=.5,n=2,pre=2)),
 ('A aec .8/.5 2f p1',dict(c='off',on=.8,off=.5,n=2,pre=1)),('A aec .8/.5 1f p1',dict(c='off',on=.8,off=.5,pre=1)),('A aec .8/.5 2f p3',dict(c='off',on=.8,off=.5,n=2,pre=3)),('raw .5',dict(c='raw')),
 ('raw .8/.5 2f p2',dict(c='raw',on=.8,off=.5,n=2,pre=2)),
 ('B high .8/.5 1f p0',dict(c='high',on=.8,off=.5)),('B high .8/.5 1f p1',dict(c='high',on=.8,off=.5,pre=1)),('B high .8/.5 2f p1',dict(c='high',on=.8,off=.5,n=2,pre=1)),('B high .8/.5 2f p2',dict(c='high',on=.8,off=.5,n=2,pre=2)),('B high .9/.5 2f p2',dict(c='high',on=.9,off=.5,n=2,pre=2)),('B .8/.5 2f p2 hold100',dict(c='high',on=.8,off=.5,n=2,pre=2,hold=5)),
 ('C rnn .5 1f',dict(c='rnn')),('C rnn .8/.5 1f p1',dict(c='rnn',on=.8,off=.5,pre=1)),('C rnn .8/.5 2f p1',dict(c='rnn',on=.8,off=.5,n=2,pre=1)),('C rnn .8/.5 2f p2',dict(c='rnn',on=.8,off=.5,n=2,pre=2)),('C rnn .8/.5 3f p3',dict(c='rnn',on=.8,off=.5,n=3,pre=3)),
 ('D rnn-after-NS .8/.5 2f p2',dict(c='rnn_ns',on=.8,off=.5,n=2,pre=2)),('E ear .7/.4 2f p2',dict(c='ear',on=.7,off=.4,n=2,pre=2))]
cl=[f'{f}_{v}' for f in('mouse','key') for v in(6,18,30,42)]+['mouse_18_noise50','mouse_18_noise80']+[f'{f}_{v}' for f in('synclick','thud','tap','knock') for v in(6,18,30)]
T={n:A.load(n)[0] for n in cl+['typing_real','typing_loud','tone1k_40','hum_40','fan_45','speech_26','speech_40','speech_26_fan10','speech_26_mouse','speech_26_key']}
print('% of events that open / mean ms sent per event (all events)'); print('gate',*cl,sep=' | ')
for n,g in G:
    g=dict(g); c=g.pop('c'); print(n,*['%.0f/%.0f'%A.clicks(s,A.gate(A.sig20(T[s],c),**g))[:2] for s in cl],sep=' | ')
print('\ngate | typing-20 open% typing-6 | tone hum fan open% | sp26 onset med/p90 lost% missed false-open% | sp40 | fan10 | click in a pause mouse key')
for n,g in G:
    g=dict(g); c=g.pop('c'); o=lambda s:A.gate(A.sig20(T[s],c),**g); q=[]
    for s in('speech_26','speech_40','speech_26_fan10'):
        r=A.speech(s,o(s)); q.append('%.0f/%.0f %.1f %d/%d f%.1f'%(r['onset_med'],r['onset_p90'],r['lost'],r['missed'],r['segs'],r['false_open']))
    print(n,*['%.1f'%(100*o(s)[200:].mean()) for s in('typing_real','typing_loud','tone1k_40','hum_40','fan_45')],*q,*['%.0f/%.0f'%A.clicks(s,o(s),.7)[:2] for s in('speech_26_mouse','speech_26_key')],sep=' | ')
print('\nspeech through each denoiser: change of level on speech frames, share of speech frames lowered by >6 dB and >12 dB')
import json
for s in('speech_26','speech_40','speech_26_fan10'):
    t=T[s]; m=np.array(json.load(open(f'{A.D}/streams/{s}.json'))['mask']).astype(bool)[:len(t)]
    for name,col,d in(('ns-high',12,2),('ns-vh',15,2),('rnnoise',20,1)):
        r=t[:-3,0]; y=t[d:d-3 or None,col][:len(r)]; k=m[:len(r)]; g=lambda x:10*np.log10((10**(x/10)).mean()); dd=(r-y)[k]
        print(s,name,'level %.1f dB'%(g(y[k])-g(r[k])),'>6dB %.1f%%'%(100*(dd>6).mean()),'>12dB %.1f%%'%(100*(dd>12).mean()),'pauses rms %.1f -> %.1f'%(g(r[~k][400:]),g(y[~k][400:])))
t=T['typing_real']; 
for n,c in(('raw',1),('ns',13),('rnn',21)): print('typing 20ms peaks p95',n,'%.1f'%np.percentile(t[400:,c],95), 'rms %.1f'%(10*np.log10((10**(t[400:,{1:0,13:12,21:20}[c]]/10)).mean())))
