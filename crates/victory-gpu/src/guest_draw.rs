//! Complete-recording proof and bounded direct-scissor packet discovery.
//! All other opcodes invalidate admission; no inference from adjacent draws.
use crate::certified_draw::Rect;

pub(crate) struct Ops<'a> {
    pub reset:u64,
    pub close:u64,
    pub scissors:u64,
    pub draw:u64,
    pub allowed:&'a [u64],
}

fn packet(stream:&[u64],start:usize)->Option<(u64,&[u64],usize)> {
    let header=*stream.get(start)?;
    let len=usize::try_from(header>>16).ok()?;
    let from=start.checked_add(1)?;
    let end=from.checked_add(len)?;
    Some((header&0xffff,stream.get(from..end)?,end))
}

// Only an entire reset-to-close recording can prove no query or external
// recording intervened. Chunked or borrowed recordings use the old path.
pub(crate) fn complete(stream:&[u64],ops:&Ops<'_>)->bool {
    let Some((op,w,mut at))=packet(stream,0) else {return false;};
    if op!=ops.reset || w.len()!=1 {return false;}
    while let Some((op,w,end))=packet(stream,at) {
        if op==ops.close {return w.is_empty() && end==stream.len();}
        if op==ops.reset || !ops.allowed.contains(&op) {return false;}
        at=end;
    }
    false
}

pub(crate) fn scissor_run(stream:&[u64],start:usize,ops:&Ops<'_>,out:&mut [Rect])->(usize,usize) {
    let mut at=start;
    let mut n=0;
    for dst in out {
        let Some((op,w,next))=packet(stream,at) else {break;};
        if op!=ops.scissors || w.len()!=3 || w[0]!=1 {break;}
        let rect=Rect {left:w[1] as i32,top:(w[1]>>32) as i32,
            right:w[2] as i32,bottom:(w[2]>>32) as i32};
        if !rect.valid() {break;}
        let Some((op,args,end))=packet(stream,next) else {break;};
        if op!=ops.draw || args!=[3,1,0,0] {break;}
        *dst=rect;n+=1;at=end;
    }
    (n,at)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn push(s:&mut Vec<u64>,op:u64,w:&[u64]) {
        s.push(op|((w.len() as u64)<<16));s.extend_from_slice(w);
    }
    #[test]
    fn dr60_complete_scope_and_runs() {
        let ops=Ops{reset:0,close:1,scissors:2,draw:3,allowed:&[2,3,4]};
        let empty=Rect{left:0,top:0,right:0,bottom:0};
        for count in 1..=64usize {
            let mut s=vec![];push(&mut s,0,&[7]);
            let start=s.len();
            for i in 0..count {
                push(&mut s,2,&[1,i as u64,1u64<<32|(i+1) as u64]);
                push(&mut s,3,&[3,1,0,0]);
            }
            let end=s.len();push(&mut s,1,&[]);
            assert!(complete(&s,&ops));
            let mut out=[empty;64];
            assert_eq!(scissor_run(&s,start,&ops,&mut out),(count,end));
            assert_eq!(out[count-1].right,count as i32);
            assert!(!complete(&s[..end],&ops));
            assert!(!complete(&s[start..],&ops));
            let mut query=s.clone();query.insert(end,5);
            assert!(!complete(&query,&ops));
            let mut unknown=s.clone();unknown.insert(start,6);
            assert!(!complete(&unknown,&ops));
            let mut cut=s.clone();cut.insert(start,0);
            assert!(!complete(&cut,&ops));
            let mut changed=s.clone();changed[start+6]=2;
            assert_eq!(scissor_run(&changed,start,&ops,&mut out),(0,start));
            for cap in 0..=count {
                let (n,at)=scissor_run(&s,start,&ops,&mut out[..cap]);
                assert_eq!(n,cap);assert_eq!(at,start+cap*9);
            }
        }
        println!("DR60 exact complete-scope, observation rejection and bounded packet runs");
    }
}
