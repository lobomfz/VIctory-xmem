//! Exact rectangular unions for caller-certified full-screen draw batches.
//! No shader inference, stale identity hashes, reordering or bounding-box fill.

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) struct Rect {
    pub left:i32,
    pub top:i32,
    pub right:i32,
    pub bottom:i32,
}

impl Rect {
    pub(crate) fn valid(self)->bool {
        self.left>=0 && self.top>=0 && self.left<self.right && self.top<self.bottom
    }

    fn union(self,other:Self)->Option<Self> {
        if !self.valid() || !other.valid() {return None;}
        if self.top==other.top && self.bottom==other.bottom && self.right==other.left {
            return Some(Self {right:other.right,..self});
        }
        if self.left==other.left && self.right==other.right && self.bottom==other.top {
            return Some(Self {bottom:other.bottom,..self});
        }
        None
    }
}

#[derive(Clone,Copy,Debug,PartialEq,Eq)]
pub(crate) struct Draw {
    pub rect:Rect,
    pub stencil:u32,
    // Exact caller-owned query/predicate segment, never a state hash.
    pub segment:u32,
}

// Geometry, pipeline, resource/view bindings and viewport are immutable
// for the entire call. Different query segments never merge. This function
// emits original indices/ranges, allowing a caller to preserve all fallback
// semantics; it has no authority to certify arbitrary shaders.
#[inline]
pub(crate) fn runs(draws:&[Draw],admitted:bool,mut emit:impl FnMut(usize,usize,Draw)) {
    if !admitted {
        for (i,&draw) in draws.iter().enumerate() {emit(i,i+1,draw);}
        return;
    }
    let mut i=0;
    while i<draws.len() {
        let start=i;
        let mut run=draws[i];
        i+=1;
        // First join horizontal tiles. A complete matching adjacent row
        // may then join vertically, but a partial row is never consumed.
        while i<draws.len() {
            let next=draws[i];
            if (next.stencil,next.segment)!=(run.stencil,run.segment) {break;}
            let Some(rect)=run.rect.union(next.rect) else {break;};
            run.rect=rect;
            i+=1;
        }
        loop {
            let mut j=i;
            let Some(mut row)=draws.get(j).copied() else {break;};
            if (row.stencil,row.segment)!=(run.stencil,run.segment) ||
                row.rect.left!=run.rect.left || row.rect.top!=run.rect.bottom {break;}
            j+=1;
            while row.rect.right<run.rect.right {
                let Some(next)=draws.get(j).copied() else {break;};
                if (next.stencil,next.segment)!=(run.stencil,run.segment) ||
                    row.rect.top!=next.rect.top || row.rect.bottom!=next.rect.bottom {break;}
                let Some(rect)=row.rect.union(next.rect) else {break;};
                row.rect=rect;
                j+=1;
            }
            if row.rect.right!=run.rect.right {break;}
            let Some(rect)=run.rect.union(row.rect) else {break;};
            run.rect=rect;
            i=j;
        }
        emit(start,i,run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dr59_partition_exact() {
        for count in 1..=16usize {
            for mask in 0..(1u32<<count.min(12)) {
                let draws:Vec<_>=(0..count).map(|i|Draw {
                    rect:Rect {left:(i%4) as i32,top:(i/4) as i32,right:(i%4+1) as i32,bottom:(i/4+1) as i32},
                    stencil:(mask>>(i%12))&1,segment:0,
                }).collect();
                for admitted in [false,true] {
                    let mut pixels=[None;16];
                    let mut cursor=0;
                    runs(&draws,admitted,|first,end,draw|{
                        assert_eq!(first,cursor);
                        if !admitted {assert_eq!(end,first+1);}
                        for y in draw.rect.top..draw.rect.bottom {
                            for x in draw.rect.left..draw.rect.right {
                                let at=(y*4+x) as usize;
                                assert!(pixels[at].replace(draw.stencil).is_none());
                            }
                        }
                        cursor=end;
                    });
                    assert_eq!(cursor,count);
                    for i in 0..16 {assert_eq!(pixels[i],draws.get(i).map(|d|d.stencil));}
                }
            }
        }
        let draws:Vec<_>=(0..256).map(|i|Draw{rect:Rect{left:i%16,top:i/16,right:i%16+1,bottom:i/16+1},stencil:1,segment:0}).collect();
        let mut n=0;
        runs(&draws,true,|a,b,d|{n+=1;assert_eq!((a,b),(0,256));assert_eq!(d.rect,Rect{left:0,top:0,right:16,bottom:16});});
        assert_eq!(n,1);
        let mut broken=draws.clone();
        broken[1].segment=1;
        runs(&broken,true,|a,b,d|assert!(broken[a..b].iter().all(|x|x.segment==d.segment)));
        let mut overlap=draws[..2].to_vec();overlap[1].rect=overlap[0].rect;
        let mut n=0;runs(&overlap,true,|_,_,_|n+=1);assert_eq!(n,2);
        let mut gap=draws[..2].to_vec();gap[1].rect.left+=1;gap[1].rect.right+=1;
        let mut n=0;runs(&gap,true,|_,_,_|n+=1);assert_eq!(n,2);
        println!("DR59 exact partition, holes, overlaps, query segments and 256->1 draw");
    }
}
