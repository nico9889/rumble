"""usage: analyse.py DATA_DIR  -- reads DATA_DIR/streams and DATA_DIR/traces."""
import sys,json,glob,os
import numpy as np
D=sys.argv[1]; NC=29
C=dict(raw=2,off=5,low=8,mod=11,high=14,vh=17,noaec=19,rnn=22,vad_nnn=23,rnn_ns=24,ear=25,ear_ns=26,ear_nnn=27,p20=28)
def load(n):
    return np.fromfile(f'{D}/traces/{n}.f32','<f4').reshape(-1,NC), json.load(open(f'{D}/streams/{n}.json'))
def sig20(t,c):
    """score of each 20 ms frame: the higher of its two halves, as the product does"""
    p=t[:,C[c]]; m=len(p)//2; return p[:2*m].reshape(m,2).max(1)
def gate(p,on=.5,off=None,n=1,pre=0,hold=10,level=None,min_db=None):
    """20 ms frames. opens after n frames in a row >= on, starts pre frames before the opening frame, closes after hold frames < off"""
    off=on if off is None else off; o=np.zeros(len(p),bool); act=False; run=below=0
    for i,v in enumerate(p):
        if level is not None and level[i]<min_db: v=0
        run=run+1 if v>=on else 0
        if not act and run>=n: act=True; below=0; o[max(0,i-pre):i]=True
        elif act:
            if v>=off: below=0
            else:
                below+=1
                if below>hold: act=False
        o[i]|=act
    return o
def clicks(name,o,step=1.6):
    _,l=load(name); r=[]
    for a,b in l['events']:
        i=int(a*50); r.append(o[i:int(i+step*50)].sum()*20)
    r=np.array(r); return 100*(r>0).mean(), r.mean(), (r[r>0].mean() if (r>0).any() else 0)
def speech(name,o):
    _,l=load(name); m=np.array(l['mask']); k=len(m)//2; m=m[:2*k].reshape(k,2).max(1).astype(bool); o=o[:k]
    idx=np.where(m)[0]; segs=[]; s=p=idx[0]
    for i in idx[1:]:
        if i-p>15:
            segs.append((s,p)); s=i
        p=i
    segs.append((s,p)); on=[];miss=0
    for a,b in segs:
        w=np.where(o[a:b+1])[0]
        if len(w)==0: miss+=1
        else: on.append(w[0]*20)
    near=np.convolve(m,np.ones(31),'same')>0
    return dict(segs=len(segs),missed=miss,onset_med=np.median(on),onset_p90=np.percentile(on,90),lost=100*(m&~o).sum()/m.sum(),false_open=100*(o&~near).sum()/max(1,(~near).sum()))
if __name__=='__main__':
    fam=['mouse','key','synclick','tap']; lv=[6,18,30,42]
    print('== 1. clicks: median raw peak -> after stage (drop dB) and speech probability')
    print('stream     | drop of peak dB: ns-high vh rnnoise | rms drop 20ms high vh rnn | peak prob median: raw noaec-high high vh nnn>vad rnn ear | frames10>=.5 mean: raw high vh nnn>vad rnn ear')
    for f in fam:
        for v in lv:
            t,l=load(f'{f}_{v}'); R=[]
            for a,b in l['events']:
                i=int(a*100); w=t[i:i+40]
                pk=lambda c:w[:,c].max()
                e=lambda c:10*np.log10((10**(w[:12,c]/10)).max())
                R.append([pk(1)-pk(13),pk(1)-pk(16),pk(1)-pk(21),e(0)-e(12),e(0)-e(15),e(0)-e(20)]+[w[:,C[c]].max() for c in('raw','noaec','high','vh','vad_nnn','rnn','ear')]+[(w[:,C[c]]>=.5).sum() for c in('raw','high','vh','vad_nnn','rnn','ear')])
            R=np.array(R); m=np.median(R,0); m[13:]=R[:,13:].mean(0)
            print(f'{f}_{v:<4}','%5.1f %5.1f %5.1f | %5.1f %5.1f %5.1f'%tuple(m[:6]),'|',' '.join('%.2f'%x for x in m[6:13]),'|',' '.join('%.1f'%x for x in m[13:]))
    print('== 2. steady noise: rms before/after, last 20 s')
    for n in('room_50','fan_45'):
        t,_=load(n); w=t[2000:]; g=lambda c:10*np.log10(np.mean(10**(w[:,c]/10)))
        print(n,'raw %.1f off %.1f low %.1f mod %.1f high %.1f vh %.1f rnnoise %.1f'%tuple(g(c) for c in(0,3,6,9,12,15,20)),'open% now',100*gate(sig20(t,'high')).mean())
    print('== 3. gates')
    G=[('NOW high .5',dict(c='high')),('on .8',dict(c='high',on=.8)),('on .9',dict(c='high',on=.9)),('on .95',dict(c='high',on=.95)),('VeryHigh .5',dict(c='vh')),('NS off .5',dict(c='off')),('VAD on raw .5',dict(c='raw')),
     ('.9/.5 1fr',dict(c='high',on=.9,off=.5)),('2fr pre1',dict(c='high',n=2,pre=1)),('3fr pre2',dict(c='high',n=3,pre=2)),('4fr pre3',dict(c='high',n=4,pre=3)),('5fr pre4',dict(c='high',n=5,pre=4)),
     ('.9/.5 2fr pre2',dict(c='high',on=.9,off=.5,n=2,pre=2)),('.9/.5 3fr pre3',dict(c='high',on=.9,off=.5,n=3,pre=3)),('.8/.5 3fr pre2',dict(c='high',on=.8,off=.5,n=3,pre=2)),('.8/.5 3fr pre3',dict(c='high',on=.8,off=.5,n=3,pre=3)),('.8/.5 4fr pre3',dict(c='high',on=.8,off=.5,n=4,pre=3)),('.8/.5 5fr pre5',dict(c='high',on=.8,off=.5,n=5,pre=5)),
     ('rnn>webrtcVAD .5',dict(c='vad_nnn')),('rnn>VAD .8/.5 2fr pre2',dict(c='vad_nnn',on=.8,off=.5,n=2,pre=2)),('rnn own p .5',dict(c='rnn')),('rnn own p .8/.5 2fr pre2',dict(c='rnn',on=.8,off=.5,n=2,pre=2)),
     ('earshot raw .5',dict(c='ear')),('ear raw .5 2fr pre2',dict(c='ear',n=2,pre=2)),('ear raw .7/.4 2fr pre3',dict(c='ear',on=.7,off=.4,n=2,pre=3)),('ear ns .5 2fr pre2',dict(c='ear_ns',n=2,pre=2)),('ear nnn .5 2fr pre2',dict(c='ear_nnn',n=2,pre=2))]
    print('gate | %events that open the gate / mean ms sent per event: mouse-6 -18 -30 -42 | key.. | synclick-18 | tap-18 | typing %open | sp26 onset med/p90 lost% missed false% | sp40 .. | fan snr10 ..')
    for name,g in G:
        g=dict(g); c=g.pop('c'); row=[]
        for f,ls in(('mouse',lv),('key',lv),('synclick',[6,18,30]),('tap',[6,18,30])):
            row.append(' '.join('%.0f/%.0f'%clicks(f'{f}_{v}',gate(sig20(load(f'{f}_{v}')[0],c),**g))[:2] for v in ls))
        t,_=load('typing_real'); row.append('%.0f%%'%(100*gate(sig20(t,c),**g)[200:].mean()))
        for s in('speech_26','speech_40','speech_26_fan10'):
            r=speech(s,gate(sig20(load(s)[0],c),**g)); row.append('%.0f/%.0f %.1f%% %d/%d f%.1f%%'%(r['onset_med'],r['onset_p90'],r['lost'],r['missed'],r['segs'],r['false_open']))
        t,_=load('speech_26_mouse'); row.append('gapclick %.0f/%.0f'%clicks('speech_26_mouse',gate(sig20(t,c),**g),.7)[:2])
        print(name,'|',' | '.join(row))
