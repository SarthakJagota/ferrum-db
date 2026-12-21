"""Validate a duration matrix. Run-level percentiles always pool workers first."""
import argparse
import csv
import json
import math
from collections import defaultdict
from html import escape
from pathlib import Path
from statistics import median

from network_report import COLORS, LABEL
from tail_runner import CLIENTS, CONTROLS, WORKLOADS, LOCK_CUTS, THRESHOLDS, fairness, matrix


def read(path, name):
    def convert(v):
        if v == "":
            return None
        try:
            return int(v) if v.isdigit() else float(v)
        except ValueError:
            return v

    with (path / (name+".csv")).open(newline="") as f:
        return [{k: convert(v) for k,v in row.items()} for row in csv.DictReader(f)]


def index(rows):
    groups = defaultdict(list)
    for row in rows:
        groups[row["run"]].append(row)
    return groups


def validate(runs, workers, smoke):
    expected = list(matrix(smoke))
    if len(runs)!=len(expected):
        raise ValueError("incomplete experiment matrix")
    for i, (r, configuration) in enumerate(zip(runs,expected),1):
        ws = workers[i]
        n = r["samples"]
        params = tuple(r[k] for k in ("rep","clients","workload","variant","rate","window_ms"))
        if (params!=configuration or r["run"]!=i or not n or r["failed"]
                or n+r["dropped"]!=r["offered"] or r["outstanding_at_deadline"]>r["clients"]
                or (r["rate"] and r["offered"]!=r["window_ms"]*r["rate"]//1000)
                or not math.isclose(r["throughput"],1e9*n/r["elapsed_ns"],abs_tol=1e-6)
                or sorted(w["worker"] for w in ws)!=list(range(r["clients"]))
                or sum(w["completed"] for w in ws)!=n or any(w["failed"] for w in ws)):
            raise ValueError(f"invalid measurement {i}")
        j = fairness([w["completed"] for w in ws],r["elapsed_ns"]/1e9)["jain"]
        if not math.isclose(j,r["jain"],abs_tol=1e-8):
            raise ValueError("fairness mismatch")
        ranks = [r[k+"_ns"] for k in ("min","p50","p90","p95","p99","p999","p9999","max")]
        hits = [r[f"gt_{cut}us"] for cut in THRESHOLDS]
        if ranks!=sorted(ranks) or hits!=sorted(hits,reverse=True) or hits[0]>n:
            raise ValueError("unordered tail observations")
        for cut, value in zip(THRESHOLDS,hits):
            if abs(100*value/n-r[f"pct_{cut}us"])>1e-7:
                raise ValueError("threshold fraction mismatch")


def lock_rows(runs, locks, events, hist):
    output = []
    for r in runs:
        if r["variant"]!="trace":
            continue
        i = r["run"]
        ws = locks[i]
        n = r["samples"]
        bins = [hist[i][0][f"bin{j}"] for j in range(32)]
        if sum(w["acquisitions"] for w in ws)!=n or sum(bins)!=n:
            raise ValueError(f"trace population mismatch in {i}")
        if len(events[i])!=sum(w["retained"] for w in ws):
            raise ValueError(f"trace event mismatch in {i}")
        if any(e["latency_ns"]!=e["wait_ns"]+e["hold_ns"]+e["residual_ns"]
               or e["done_ns"]-e["sent_ns"]!=e["latency_ns"] for e in events[i]):
            raise ValueError(f"trace interval mismatch in {i}")
        item = dict(run=i, clients=r["clients"], acquisitions=n,
                    eligible=sum(w["eligible"] for w in ws), retained=len(events[i]))
        for metric in ("wait","hold"):
            item[metric+"_mean_us"] = sum(w[metric+"_total_ns"] for w in ws)/n/1000
            item[metric+"_max_us"] = max(w[metric+"_max_ns"] for w in ws)/1000
        for cut in LOCK_CUTS:
            field=f"wait_gt_{cut}us"
            item[field]=sum(w[field] for w in ws)
        for rank in (50,95,99):
            b=next(j for j in range(32) if sum(bins[:j+1])*100>=rank*n)
            item[f"wait_p{rank}_upper_us"]=2**b/1000 if b<31 else item["wait_max_us"]
        output.append(item)
    return output


def chart(path, title, note, xs, series, units, axis="Concurrent clients", log=False, dots=False):
    """Categorical x, measured medians with min/max or all worker observations."""
    vals = [v for groups in series.values() for obs in groups for v in obs]
    if log and min(vals)>0:
        lo,hi = math.floor(math.log10(min(vals))),math.ceil(math.log10(max(vals)))
        hi = max(lo+1,hi)
        ticks = [10**k for k in range(lo,hi+1)]
        def y(v):
            return 432-280*(math.log10(v)-lo)/(hi-lo)
        units+=" · log scale"
    else:
        hi = max(vals) or 1
        lo = 0
        if units.startswith("Jain"):
            hi = 1
            lo = min(.99,math.floor(min(vals)*100)/100)
        ticks = [lo+(hi-lo)*k/5 for k in range(6)]
        def y(v):
            return 432-280*(v-lo)/(hi-lo)
    svg = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1000 540" role="img">',
           f'<title>{escape(title)}</title>', '<rect width="1000" height="540" fill="white"/>',
           '<g font-family="Segoe UI, sans-serif" fill="#152d42">']

    def text(a,b,s,sz=14,anchor="start"):
        svg.append(f'<text x="{a}" y="{b}" font-size="{sz}" text-anchor="{anchor}">{escape(str(s))}</text>')

    def line(a,b,c,d,color,width=1):
        svg.append(f'<path d="M{a:.2f} {b:.2f} L{c:.2f} {d:.2f}" stroke="{color}" stroke-width="{width}"/>')

    text(30,37,title,24)
    text(30,65,note,15)
    text(119,131,units)
    for tick in ticks:
        line(116,y(tick),952,y(tick),"#dce4ef")
        text(103,y(tick)+5,f"{tick:,.5g}",13,"end")
    for i,x in enumerate(xs):
        text(116+(i+.5)*836/len(xs),459,x,14,"middle")
    text(534,488,axis,15,"middle")
    text(534,515,"Each dot is one worker in one run. Horizontal spread separates overlapping points."
         if dots else "Dots show run medians. Whiskers span all repetitions.",13,"middle")
    for j,(label,groups) in enumerate(series.items()):
        color=COLORS[j]
        line(115+211*j,96,133+211*j,96,color,5)
        text(141+211*j,101,LABEL.get(label,label))
        for i,obs in enumerate(groups):
            x=116+(i+.5)*836/len(xs)+(j-(len(series)-1)/2)*18
            if not dots:
                line(x,y(min(obs)),x,y(max(obs)),color,2)
                for limit in (min(obs),max(obs)):
                    line(x-5,y(limit),x+5,y(limit),color,2)
            for k,v in enumerate(obs if dots else [median(obs)]):
                dx=((k*17)%41-20)*1.45 if dots else 0
                svg.append(f'<circle cx="{x+dx:.2f}" cy="{y(v):.2f}" r="{2.8 if dots else 4.6}" '
                           f'fill="{color}" opacity="{.65 if dots else 1}"><title>'
                           f'{escape(label)} · {xs[i]} · {v:,.5g}</title></circle>')
    svg.append("</g></svg>")
    content = "\n".join(svg)+"\n"
    if path is None:
        return content
    path.write_text(content, encoding="utf-8")


def plots(path, groups, workers, lock_data):
    links=[]
    def draw(name,title,note,xs,series,units,**options):
        chart(path/(name+".svg"),title,note,xs,series,units,**options)
        links.append(f"![{title}]({name}.svg)\n")

    def points(metric, work, xs=CLIENTS, variant="plain", scale=1):
        return [[r[metric]/scale for r in groups[work,n,variant,0]] for n in xs]

    def sample_note(works, xs, variants=("plain",)):
        n=sum(r["samples"] for work in works for x in xs for v in variants for r in groups[work,x,v,0])
        return f"Depth 1 · 3 runs per setting · {n:,} replies · GET uses 10,000 keys × 64 B"

    note=sample_note(WORKLOADS,CLIENTS)
    for rank,label in [("p99","99"),("p999","99.9"),("p9999","99.99")]:
        draw(rank, f"p{label} latency by concurrency", note,CLIENTS,
             {w.upper() if w not in LABEL else w:points(rank+"_ns",w,scale=1000) for w in WORKLOADS},
             "Latency (µs)",log=True)
    draw("fairness","Completed operations by worker · fairness",note,CLIENTS,
         {w.upper() if w not in LABEL else w:points("jain",w) for w in WORKLOADS},"Jain index (1 = equal progress)")
    note=sample_note(["get"],CLIENTS)
    draw("workers","GET worker throughput distribution",note,CLIENTS,
         {"GET":[[w["commands_s"] for r in groups["get",n,"plain",0] for w in workers[r["run"]]]
                 for n in CLIENTS]},"Commands/s per worker",dots=True,log=True)
    draw("exceedances","GET requests exceeding the threshold",note,CLIENTS,
         {label:points(f"pct_{cut}us","get") for label,cut in [("> 1 ms",1000),("> 10 ms",10000)]},
         "Share of completed requests (%)")
    draw("waits","GET lock wait distribution",sample_note(["get"],CONTROLS,["trace"]),LOCK_CUTS,
         {f"{n} clients":[[100*l[f"wait_gt_{cut}us"]/l["acquisitions"] for l in lock_data
                           if l["clients"]==n] for cut in LOCK_CUTS] for n in CONTROLS},
         "Acquisitions above threshold (%)",axis="Strict wait threshold (µs)")
    for variant,title,name in [("trace","Effect of lock tracing","Traced"),
                               ("nodelay","Effect of server TCP_NODELAY","Both enabled")]:
        draw(variant,title+" on GET p99.99",sample_note(["get"],CONTROLS,["plain",variant]),CONTROLS,
             {"Default":points("p9999_ns","get",CONTROLS,scale=1000),
              name:points("p9999_ns","get",CONTROLS,variant,1000)},"Latency (µs)",log=True)
    return links


def central(rows, field):
    values = [r[field] for r in rows if r[field] is not None]
    return median(values) if values else None


def cpu_ok(r):
    # A delayed sampler can include teardown, or miss the load altogether.
    return (r["cpu_interval_s"] and r["cpu_interval_s"] <= r["window_ms"]/1000 - .30
            and r["server_cores"] > 0 and r["client_cores"] > 0
            and min(r["server_threads"], r["client_threads"]) >= r["clients"])


def diagnostics(lines, groups, workers, locks, events):
    lines.extend(["", "## GET progress and CPU", "",
                  "Rates are medians of run-level worker statistics. Gap includes the first dispatch "
                  "and the drain. CPU uses core equivalents, excluding missing or overlong samples. "
                  "Thread counts include sleeping threads. See [worker records](workers.csv).", "",
                  "| Clients | Min/s | Median/s | Max/s | CV | Largest gap µs | Server/client threads | CPU pairs | Server/client cores |",
                  "| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"])
    for n in CLIENTS:
        rs=groups.get(("get",n,"plain",0))
        if not rs:
            continue
        valid=[r for r in rs if cpu_ok(r)]
        cpu=" / ".join(f"{central(valid,k+'_cores'):.2f}" for k in ("server","client")) if valid else "—"
        threads=" / ".join(str(central(rs,k+"_threads") or "—") for k in ("server","client"))
        rates=" | ".join(f"{central(rs,k+'_s'):,.0f}" for k in ("min","median","max"))
        worst=max(w["gap_ns"] for r in rs for w in workers[r["run"]])
        lines.append(f"| {n} | {rates} | {central(rs,'cv'):.3f} | {worst/1000:,.1f} | "
                     f"{threads} | {len(valid)} | {cpu} |")
    if not any(events.values()):
        return
    lines.extend(["","## Same-request GET examples","",
                  "The largest retained client latency in each traced run. Sequence starts at one "
                  "after warmup. Residual is client latency less both server intervals for this "
                  "same request. All durations are µs. [Event data](events.csv)", "",
                  "| Clients | Run | Worker | Seq | Client | Wait | Hold | Residual |",
                  "| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"])
    for l in locks:
        i=l["run"]
        if events[i]:
            e=max(events[i], key=lambda x:x["latency_ns"])
            times=" | ".join(f"{e[k+'_ns']/1000:,.1f}" for k in ("latency","wait","hold","residual"))
            lines.append(f"| {l['clients']} | {i} | {e['worker']} | {e['seq']} | {times} |")
    lines.extend(["","## GET controls","",
                  "Change uses the ratio of run medians against the plain server. Same number of clients "
                  "and identical load configuration in both arms. No significance test is implied.", "",
                  "| Clients | Variant | Replies | Rate change | p99 µs | p99.9 µs | p99.99 µs |",
                  "| ---: | --- | ---: | ---: | ---: | ---: | ---: |"])
    for n in CONTROLS:
        base=groups.get(("get",n,"plain",0))
        if not base:
            continue
        for variant in ("trace","nodelay"):
            rs=groups["get",n,variant,0]
            change=100*(central(rs,"throughput")/central(base,"throughput")-1)
            ps=" | ".join(f"{central(rs,k+'_ns')/1000:,.1f}" for k in ("p99","p999","p9999"))
            lines.append(f"| {n} | {variant} | {sum(r['samples'] for r in rs):,} | {change:+.2f}% | {ps} |")


def generate(path):
    env=json.loads((path/"environment.json").read_text())
    smoke=env["mode"]=="smoke"
    runs=read(path,"runs")
    workers=index(read(path,"workers"))
    events=index(read(path,"events")) if (path/"events.csv").exists() else defaultdict(list)
    validate(runs,workers,smoke)
    lock_data=lock_rows(runs,index(read(path,"locks")),events,index(read(path,"histograms")))
    groups=defaultdict(list)
    for r in runs:
        groups[r["workload"],r["clients"],r["variant"],r["rate"]].append(r)
    summaries=[]
    lines=["# Tail latency and worker progress","",
           "Latency is in µs. Every percentile pools all client samples within one run. "
           "Tables show the median of those run statistics. Counts are summed across repetitions. "
           "The minimum run population determines how well each extreme rank is supported. "
           "A dagger flags fewer than 100,000 samples in at least one run, giving fewer than ten "
           "observations beyond the nominal p99.99 rank. Below 10,000, p99.99 is the maximum.",
           "", "[Run distributions and threshold counts](runs.csv) · [Workers](workers.csv) · "
           "[Lock summaries](lock_summary.csv) · [Arrival examples](arrivals.csv)", ""]
    if not smoke:
        lines.extend(plots(path,groups,workers,lock_data))
    lines.extend(["## Closed loop","",
                  "| Workload | Clients | Server | Samples | Min run | Commands/s | p50 | p90 | p95 | p99 | p99.9 | p99.99 | Worst | Jain |",
                  "| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"])
    for (work,n,variant,rate),rs in groups.items():
        pop=sum(r["samples"] for r in rs)
        least=min(r["samples"] for r in rs)
        record=dict(workload=work,clients=n,variant=variant,rate=rate,runs=len(rs),samples=pop,
                    min_run=least,rank_warning=least<100000)
        record["cpu_pairs"]=sum(1 for r in rs if cpu_ok(r))
        for k in ("throughput","min_ns","mean_ns","sd_ns","p50_ns","p90_ns","p95_ns","p99_ns",
                  "p999_ns","p9999_ns","max_ns","min_s","median_s","max_s","sd_s","cv","ratio","jain",
                  "server_cores","client_cores","server_threads","client_threads","delay_p99_ns","arrival_p99_ns"):
            vals=[r[k] for r in rs if r[k] is not None and (not k.endswith("_cores") or cpu_ok(r))]
            record[k]=median(vals) if vals else None
        record["worst_ns"]=max(r["max_ns"] for r in rs)
        record["dropped"]=sum(r["dropped"] for r in rs)
        for cut in THRESHOLDS:
            hits=sum(r[f"gt_{cut}us"] for r in rs)
            record[f"gt_{cut}us"]=hits
            record[f"pct_{cut}us"]=100*hits/pop
        summaries.append(record)
        if rate:
            continue
        ranks=" | ".join(f"{record[k+'_ns']/1000:,.1f}" for k in ("p50","p90","p95","p99","p999","p9999"))
        lines.append(f"| {work} | {n} | {variant} | {pop:,} | {least:,}{'†' if least<100000 else ''} | "
                     f"{record['throughput']:,.0f} | {ranks} | {record['worst_ns']/1000:,.1f} | {record['jain']:.5f} |")
    lines.extend(["","## Fixed arrivals · eight GET workers","",
                  "| Offered/s | Delivered/s | Completions | Dropped | p99 dispatch lag µs | p99 sent to reply µs | p99 scheduled to reply µs |",
                  "| ---: | ---: | ---: | ---: | ---: | ---: | ---: |"])
    for s in summaries:
        if s["rate"]:
            lines.append(f"| {s['rate']:,} | {s['throughput']:,.0f} | {s['samples']:,} | {s['dropped']:,} | "
                         f"{s['delay_p99_ns']/1000:.1f} | {s['p99_ns']/1000:.1f} | {s['arrival_p99_ns']/1000:.1f} |")
    diagnostics(lines,groups,workers,lock_data,events)
    for name, rows in [("summary",summaries),("lock_summary",lock_data)]:
        with (path/(name+".csv")).open("w",newline="") as file:
            writer=csv.DictWriter(file,fieldnames=list(rows[0]),lineterminator="\n")
            writer.writeheader()
            writer.writerows(rows)
    (path/"report.md").write_text("\n".join(lines)+"\n",encoding="utf-8")
    print(f"Validated {len(runs)} runs, {len(summaries)} settings, {sum(r['samples'] for r in runs):,} replies")


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory",type=Path)
    generate(parser.parse_args().directory)
