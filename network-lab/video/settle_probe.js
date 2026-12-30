// Install before playback. Compare sampled luma directly to unfiltered 1080p I420.
encoded => {
  const refs=encoded.map(s=>Uint8Array.fromBase64(s));
  const samples=window.log.stats.quality=[];
  window.snapshotSlots=[72,108,196,312,390,600];
  const W=1920,H=1080;
  let previous;
  function score(y,ref,x0,y0,width,height,step,edges) {
    let sum=0, n=0;
    for(let r=y0;r+8<=y0+height;r+=step)for(let c=x0;c+8<=x0+width;c+=step){
      let a=0,b=0,xy=0,xx=0,yy=0,lo=255,hi=0;
      for(let i=0;i<8;i++)for(let j=0;j<8;j++){
        const p=(r+i)*W+c+j, u=ref[p],v=y[p];
        a+=u;b+=v;xy+=u*v;xx+=u*u;yy+=v*v;lo=Math.min(lo,u);hi=Math.max(hi,u);
      }
      if(edges && hi-lo<24) continue;
      a/=64;b/=64;
      sum+=(2*a*b+6.5025)*(2*(xy/64-a*b)+58.5225)/
         ((a*a+b*b+6.5025)*((xx+yy)/64-a*a-b*b+58.5225));
      n++;
    }
    return +(sum/n).toFixed(5);
  }
  window.settleProbe=async(frame,id)=>{
    const buf=new Uint8Array(W*H*3/2);
    await frame.copyTo(buf,{layout:[{offset:0,stride:W},{offset:W*H,stride:W/2},{offset:W*H*5/4,stride:W/2}]});
    const ref=refs[id<240?0:1];
    let changed=0;
    if(previous)for(let r=120;r<1016;r+=4)for(let c=864;c<1888;c+=4){
      const k=r*W+c;
      if(Math.abs(buf[k]-previous[k])>=4)changed++;
    }
    samples.push([id,score(buf,ref,864,120,1024,896,32,false),
      score(buf,ref,56,136,544,728,16,true),changed]);
    previous=buf;
  };
}
