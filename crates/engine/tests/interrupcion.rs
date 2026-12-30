use simplerec_engine::*;
use std::{fs, path::PathBuf,process::Command,sync::Arc,thread,time::{Duration,Instant}};

#[test]
fn grabador_hijo(){
 let Some(output)=std::env::var_os("SIMPLEREC_CUT_PATH") else{return};
 let path=PathBuf::from(output);
 set_state_dir(path.parent().unwrap().into());
 let r=RecordRequest{
   source:list_sources().into_iter().find(|s|matches!(s.id,SourceId::Monitor(_))).unwrap().id,
   region:None,fps:30,resolution:Resolution::P720,quality:Quality::Medium,
   codec:if path.ends_with("hevc.mp4"){Codec::Hevc}else{Codec::H264},
   hardware:true,cursor:true,separate_tracks:false,path,
 };
 let _rec=Recorder::start(r,&AudioHub::new(),Arc::new(||{})).unwrap();
 thread::sleep(Duration::from_secs(30));
}

#[test]
fn recupera_un_grabador_interrumpido(){
 let Some(screen)=list_sources().into_iter().find(|s|matches!(s.id,SourceId::Monitor(_))) else{return};
 let dir=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../pruebas").join(format!("motor-corte-{}",std::process::id()));
 fs::create_dir_all(&dir).unwrap();
 for (file,tag) in [("avc.mp4",b"avc1"),("hevc.mp4",b"hvc1")] {
    if tag==b"hvc1"&&!capabilities(screen.id).hevc_hw{continue}
    let path=dir.join(file);
    let mut child=Command::new(std::env::current_exe().unwrap()).args(["--exact","grabador_hijo"]).env("SIMPLEREC_CUT_PATH",&path).spawn().unwrap();
    let start=Instant::now();
    loop{
       if let Some(code)=child.try_wait().unwrap(){panic!("El proceso terminó antes de tiempo: {code}")}
       if start.elapsed()>Duration::from_secs(15) || fs::read(&path).is_ok_and(|data|data.windows(4).any(|s|s==b"moof")){break}
       thread::sleep(Duration::from_millis(100));
    }
    let active=recovery::recover(&dir);
    child.kill().unwrap();child.wait().unwrap();
    assert!(active.is_empty());
    assert!(fs::read(&path).unwrap().windows(4).any(|s|s==b"moof"));
    let recovered=recovery::recover(&dir);
    assert_eq!(recovered.len(),1);
    assert!(recovered[0].ok,"{recovered:?}");
    let data=fs::read(&path).unwrap();
    for kind in [tag,b"stts",b"moov",b"mdat"]{assert!(data.windows(4).any(|s|s==kind));}
    // Los fragmentos originales quedan como bytes sin referenciar dentro de mdat.
    let mut at=0;
    while at<data.len(){
        let len=u32::from_be_bytes(data[at..at+4].try_into().unwrap());
        assert_ne!(&data[at+4..at+8],b"moof");
        let size=match len{
            0=>data.len()-at,
            1=>usize::try_from(u64::from_be_bytes(data[at+8..at+16].try_into().unwrap())).unwrap(),
            _=>len as usize
        };
        assert!(size>=8);
        at+=size;
    }
    assert_eq!(at,data.len());
    fs::remove_file(path).unwrap();
 }
 fs::remove_dir(dir).unwrap();
}
