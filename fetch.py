import csv,io,json,random,subprocess,sys,zipfile,time
from concurrent.futures import ThreadPoolExecutor
import xml.etree.ElementTree as ET
W=sys.argv[1]; O=W+'/out'; R='repos/aakshintala/fiber'; T0=time.time()
def gh(*a,binary=False):
    try: p=subprocess.run(['gh','api',*a],capture_output=True,timeout=60)
    except subprocess.TimeoutExpired: return None
    if p.returncode:
        if b'rate limit' in p.stderr.lower(): raise SystemExit('rate limit')
        return None
    return p.stdout if binary else json.loads(p.stdout)
def arts(name):
    page=1;out=[]
    while True:
        r=gh(f'{R}/actions/artifacts?name={name}&per_page=100&page={page}')
        out+=r['artifacts']
        if len(r['artifacts'])<100:return [a for a in out if not a['expired']]
        page+=1
def files(a):
    if time.time()-T0>480: return None
    b=gh(f"{R}/actions/artifacts/{a['id']}/zip",binary=True)
    if not b:return None
    z=zipfile.ZipFile(io.BytesIO(b))
    return [(i.filename,z.read(i).decode('utf-8','replace')) for i in z.infolist() if i.file_size<50_000_000]
def writer(n,h):
    f=open(f'{O}/{n}','w',buffering=1);w=csv.writer(f,lineterminator='\n');w.writerow(h);return w
def meta(a):
    w=a.get('workflow_run') or {}
    return [a['id'],w.get('id'),a['created_at'],w.get('head_branch'),w.get('head_sha')]
H=['artifact','run','created','branch','sha']
q='query($c:String){repository(owner:"aakshintala",name:"fiber"){issues(first:100,after:$c){pageInfo{hasNextPage endCursor}nodes{number title state stateReason createdAt closedAt labels(first:20){nodes{name}} closedByPullRequestsReferences(first:5,includeClosedPrs:true){nodes{number merged}}}}}}'
c=None;w=writer('issues.csv',['number','state','reason','created','closed','labels','merged_prs','title']);n=0
while True:
    r=gh('graphql','-f','query='+q,*(['-f','c='+c] if c else []))['data']['repository']['issues']
    for i in r['nodes']:
        n+=1;w.writerow([i['number'],i['state'],i['stateReason'],i['createdAt'],i['closedAt'],';'.join(l['name'] for l in i['labels']['nodes']),';'.join(str(p['number']) for p in i['closedByPullRequestsReferences']['nodes'] if p['merged']),i['title']])
    if not r['pageInfo']['hasNextPage']:break
    c=r['pageInfo']['endCursor']
print('issues',n,flush=True)
ex=ThreadPoolExecutor(6)
idx=writer('coverage.csv',['artifact_name','available','fetched','oldest_available','newest_available'])
def pick(name,cap,keep=0):
    al=sorted(arts(name),key=lambda a:a['created_at'],reverse=True)
    s=al[:keep]+random.Random(2455).sample(al[keep:],max(0,min(cap-keep,len(al)-keep)))
    return al,s
def cov(name,al,n):
    idx.writerow([name,len(al),n,al[-1]['created_at'],al[0]['created_at']]);print(name,n,'of',len(al),flush=True)
for name,cap in(('new-breaks',150),('flaky-tests-macos-26',200),('flaky-tests-ubuntu-24.04-arm',200)):
    al,s=pick(name,cap);w=writer(name+'.csv',H+['file','line']);n=0
    for a,fs in zip(s,ex.map(files,s)):
        if fs is None:continue
        n+=1
        for fn,t in fs:
            lines=t.splitlines()
            if name=='new-breaks' and len(t)>4000: lines=[l for l in lines if 'FAIL' in l][:100]
            for l in lines: w.writerow(meta(a)+[fn,l[:300]])
    cov(name,al,n)
al,s=pick('junit',300,30)
fw=writer('junit-failures.csv',H+['kind','binary','test','seconds']);rw=writer('junit-runs.csv',H+['testcases'])
times={};n=0;timed=0
for i,(a,fs) in enumerate(zip(s,ex.map(files,s))):
    if fs is None:continue
    n+=1;c=0;rows=[]
    for fn,t in fs:
        if not fn.endswith('.xml'):continue
        try:root=ET.fromstring(t)
        except ET.ParseError:continue
        for tc in root.iter('testcase'):
            c+=1;k=(tc.get('classname'),tc.get('name'))
            for ch in tc:
                if ch.tag in('failure','error','flakyFailure','flakyError','rerunFailure','rerunError'):
                    fw.writerow(meta(a)+[ch.tag,*k,tc.get('time')])
            rows.append((k,float(tc.get('time') or 0)))
    rw.writerow(meta(a)+[c])
    if i<30 and c>1000:
        timed+=1
        for k,v in rows: times.setdefault(k,[]).append(v)
    if n%40==0 or i==len(s)-1 or i==29:
        w=writer('test-seconds.csv',['binary','test','runs','mean_seconds','max_seconds'])
        for k,v in sorted(times.items(),key=lambda x:-sum(x[1])/len(x[1])):
            w.writerow([*k,len(v),round(sum(v)/len(v),3),round(max(v),3)])
w=writer('test-seconds.csv',['binary','test','runs','mean_seconds','max_seconds'])
for k,v in sorted(times.items(),key=lambda x:-sum(x[1])/len(x[1])):
    w.writerow([*k,len(v),round(sum(v)/len(v),3),round(max(v),3)])
cov('junit',al,n);print('timed',timed,'tests',len(times))
