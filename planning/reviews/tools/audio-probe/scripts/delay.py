import numpy as np,subprocess,sys
from scipy.signal import hilbert
S,P=sys.argv[1:]
FS=48000;x=np.zeros(FS*6);t=np.arange(960)/FS;w=np.hanning(960)*np.sin(2*np.pi*2000*t)*9000
for k in range(8): a=FS+k*FS//2; x[a:a+960]+=w
x=x+np.random.default_rng(0).normal(size=len(x))*3
x.astype('<i2').tofile(f'{S}/dl.raw'); np.ones(300,'u1').tofile(f'{S}/ones.u8')
def pk(y): 
    e=np.abs(hilbert(y)); return [int(np.argmax(e[FS+k*FS//2-2000:FS+k*FS//2+6000])) for k in range(8)]
r=np.array(pk(x))
for s in('nnn','webrtc','aec','ns','rnnoise','rnnoise-no-aec'):
    subprocess.run([P,'dump',s,f'{S}/dl.raw',f'{S}/dlo.raw'],check=True); y=np.fromfile(f'{S}/dlo.raw','<i2').astype(float); print(s,'delay ms',np.median(np.array(pk(y))-r)/48)
subprocess.run([P,'gain','20','webrtc',f'{S}/dl.raw',f'{S}/ones.u8',f'{S}/dlo.raw'],check=True); y=np.fromfile(f'{S}/dlo.raw','<i2').astype(float); print('webrtc+agc','delay ms',np.median(np.array(pk(y))-r)/48)
