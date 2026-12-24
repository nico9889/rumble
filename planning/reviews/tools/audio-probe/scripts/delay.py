import numpy as np,subprocess,sys
S,P=sys.argv[1:]
FS=48000;x=np.zeros(FS*6);t=np.arange(1920)/FS;w=np.hanning(1920)*np.sin(2*np.pi*(400+800*t/t[-1])*t)*9000
for k in range(8): a=FS+k*FS//2; x[a:a+1920]+=w
x=x+np.random.default_rng(0).normal(size=len(x))*3
x.astype('<i2').tofile(f'{S}/dl.raw'); np.ones(300,'u1').tofile(f'{S}/ones.u8')
# Where the output is most like the tone, not where it is loudest: RNNoise changes the envelope.
def pk(y): return [int(np.argmax(np.correlate(y[FS+k*FS//2-2000:FS+k*FS//2+6000],w,'valid'))) for k in range(8)]
r=np.array(pk(x))
for s in('nnn','webrtc','aec','ns','rnnoise','rnnoise-no-aec'):
    subprocess.run([P,'dump',s,f'{S}/dl.raw',f'{S}/dlo.raw'],check=True); y=np.fromfile(f'{S}/dlo.raw','<i2').astype(float); print(s,'delay ms',np.median(np.array(pk(y))-r)/48)
subprocess.run([P,'gain','20','webrtc',f'{S}/dl.raw',f'{S}/ones.u8',f'{S}/dlo.raw'],check=True); y=np.fromfile(f'{S}/dlo.raw','<i2').astype(float); print('webrtc+agc','delay ms',np.median(np.array(pk(y))-r)/48)
