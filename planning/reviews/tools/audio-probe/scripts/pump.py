"""usage: pump.py DATA_DIR PROBE -- does the AGC gain rise in near silence? NS then AGC on every frame."""
import sys,subprocess; import numpy as np
D,P=sys.argv[1:3]
for s in('mouse_18','synclick_18','room_50'):
    n=len(np.fromfile(f'{D}/streams/{s}.raw','<i2'))//960; np.ones(n,'u1').tofile(f'{D}/m.u8')
    subprocess.run([P,'agc-start','15',f'{D}/streams/{s}.raw',f'{D}/m.u8',f'{D}/o.f32'],check=True); r=np.fromfile(f'{D}/o.f32','<f4').reshape(-1,3); g=r[:,1]-r[:,0]
    print(s,'gain dB at 1 s,3.5 s,10,20,38 s',[round(float(np.median(g[int(x*100)-20:int(x*100)])),1) for x in(1,3.5,10,20,38)])
