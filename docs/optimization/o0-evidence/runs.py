import json,os,sys,datetime
root=os.path.expanduser('~/.fullrepo-agent/runs')
rows=[]
for d in os.listdir(root):
    p=os.path.join(root,d)
    try: r=json.load(open(os.path.join(p,'run.json')))
    except: continue
    try: e=json.load(open(os.path.join(p,'exit.json')))
    except: e={}
    sz=lambda n: os.path.getsize(os.path.join(p,n)) if os.path.exists(os.path.join(p,n)) else 0
    rows.append((r['started_ms'],e.get('ended_ms'),e.get('exit_code'),e.get('timed_out'),r['workspace'][-6:],r['pty'],sz('stdout'),sz('stderr'),os.path.exists(os.path.join(p,'interrupted'))))
rows.sort()
prev=None
tot_exec=0
for s,en,code,to,ws,pty,o,er,intr in rows:
    dur=(en-s)/1000 if en else None
    gap=(s-prev)/1000 if prev else None
    if dur: tot_exec+=dur
    print(datetime.datetime.utcfromtimestamp(s/1000).strftime('%m-%d %H:%M:%S'), ws, 'pty' if pty else '   ', f"dur={dur if dur is None else round(dur,1)}", f"gap={gap if gap is None else round(gap,1)}", f"exit={code}", 'TO' if to else '', f"out={o} err={er}", 'INTR' if intr else '')
    prev=en or s
print('runs',len(rows),'exec_s',round(tot_exec,1),'span_s',round((rows[-1][1] or rows[-1][0])/1000-rows[0][0]/1000,1))
