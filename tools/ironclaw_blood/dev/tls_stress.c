// Many threads on the TLS shim at once, against an echoing server: whole answers, connections cut off,
// connections closed under a reader, stale handles. `dev/tls-check --stress` builds it twice, under the
// address and the thread checker, and runs both.
//
// OpenSSL 4 keeps the names of algorithms in a table that is read without a lock: an entry is written whole, then
// published with release and read with acquire (`crypto/hashtable/hashtable.c`, `crypto/core_namemap.c`). The
// system's library is not built for the thread checker, which therefore misses the publishing and now and then
// reports the entry. Hushing the library would hide mistakes of the shim as well, so `settle` has OpenSSL fill that
// table by a connection of its own, before there are threads. The shim itself still starts under all of them at once.
#include <arpa/inet.h>
#include <dlfcn.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>
int64_t zlo_tls_open(int32_t, const uint8_t *, size_t, uint64_t, char *, size_t);
int64_t zlo_tls_handshake(uint64_t, int64_t, char *, size_t);
int64_t zlo_tls_read(uint64_t, uint8_t *, size_t, int64_t, char *, size_t);
int64_t zlo_tls_write(uint64_t, const uint8_t *, size_t, int64_t, char *, size_t);
int64_t zlo_tls_name(uint64_t, char *, size_t);
void zlo_tls_close(uint64_t); void zlo_tls_release(uint64_t);
static int port; static atomic_int good, bad, stale, cut;
static int dial(void){ int f=socket(AF_INET,SOCK_STREAM,0); struct sockaddr_in a={.sin_family=AF_INET,.sin_port=htons(port)}; inet_pton(AF_INET,"127.0.0.1",&a.sin_addr); if(connect(f,(void*)&a,sizeof a)){close(f);return -1;} return f; }
#ifndef __APPLE__
static int settle(void){
  void *crypto=dlopen("libcrypto.so.4",RTLD_NOW|RTLD_LOCAL), *lib=crypto?dlopen("libssl.so.4",RTLD_NOW|RTLD_LOCAL):0; if(!lib)return 1; // older ones have no such table
  void *(*method)(void)=dlsym(lib,"TLS_client_method"), *(*context)(void*)=dlsym(lib,"SSL_CTX_new"), *(*new)(void*)=dlsym(lib,"SSL_new");
  int (*paths)(void*)=dlsym(lib,"SSL_CTX_set_default_verify_paths"), (*on)(void*,int)=dlsym(lib,"SSL_set_fd"), (*greet)(void*)=dlsym(lib,"SSL_connect");
  void (*drop)(void*)=dlsym(lib,"SSL_free"), (*end)(void*)=dlsym(lib,"SSL_CTX_free");
  if(!method||!context||!new||!paths||!on||!greet||!drop||!end)return 0;
  void *all=context(method()); if(!all)return 0;
  int f=dial(); void *one=new(all); int ok=f>=0&&one&&paths(all)==1&&on(one,f)==1&&greet(one)==1;
  drop(one); end(all); if(f>=0)close(f); return ok; }
#endif
// Beside a reader on the same connection: one of the two is turned away, then the connection goes from under it.
static void *side(void *h){ uint8_t *o=malloc(65536); char err[160]; memset(o,1,65536); for(int i=0;i<20;i++){ zlo_tls_write(*(uint64_t*)h,o,65536,0,err,sizeof err); zlo_tls_read(*(uint64_t*)h,o,64,0,err,sizeof err); o[0]=1; } free(o); zlo_tls_close(*(uint64_t*)h); return 0; }
static void *run(void *arg){ unsigned seed=(unsigned)(uintptr_t)arg; char err[160];
  for(int i=0;i<40;i++){ int f=dial(); if(f<0){bad++;continue;}
    int64_t h=zlo_tls_open(f,(const uint8_t*)"localhost",9,5000,err,sizeof err); if(h<0){bad++;close(f);continue;}
    int64_t r; while((r=zlo_tls_handshake(h,20,err,sizeof err))==-1){}
    if(r!=1){ fprintf(stderr,"hs %s\n",err); bad++; zlo_tls_close(h); continue; }
    size_t n=1+rand_r(&seed)%200000; uint8_t *o=malloc(n),*in=malloc(n); for(size_t k=0;k<n;k++)o[k]=(uint8_t)(k*7+i)&127;
    int mode=rand_r(&seed)%5;
    if(mode==0){ o[0]=255; zlo_tls_write(h,o,1,1000,err,sizeof err); int64_t q=zlo_tls_read(h,in,n,2000,err,sizeof err); if(q<=0)cut++; else bad++; for(int z=0;z<3;z++) zlo_tls_write(h,o,n,50,err,sizeof err); zlo_tls_close(h); }
    else if(mode==1){ uint64_t hh=(uint64_t)h; pthread_t t; pthread_create(&t,0,side,&hh); zlo_tls_read(h,in,n,30,err,sizeof err); pthread_join(t,0); if(zlo_tls_read(h,in,n,0,err,sizeof err)==-2)stale++; else bad++; }
    else { size_t sent=0,got=0; int ok=1; while(got<n&&ok){ if(sent<n){ size_t m=n-sent>16384?16384:n-sent; int64_t w=zlo_tls_write(h,o+sent,m,0,err,sizeof err); if(w>0)sent+=w; else if(w!=-1)ok=0; }
        int64_t q=zlo_tls_read(h,in+got,n-got,sent<n?0:1000,err,sizeof err); if(q>0)got+=q; else if(q!=-1)ok=0; }
      char nm[300]; if(ok&&!memcmp(o,in,n)&&zlo_tls_name(h,nm,sizeof nm)==9)good++; else {bad++;fprintf(stderr,"echo %s\n",err);} zlo_tls_close(h); zlo_tls_close(h); }
    free(o);free(in); }
  return 0; }
int main(int c,char**v){ port=atoi(v[1]);
#ifndef __APPLE__
  if(c>2&&!settle()){ printf("OpenSSL alone does not reach the server\n"); return 1; }
#endif
  pthread_t t[24]; for(long i=0;i<24;i++)pthread_create(&t[i],0,run,(void*)(i+1)); for(int i=0;i<24;i++)pthread_join(t[i],0);
  char err[160]; int f=dial(); int64_t h=zlo_tls_open(f,(const uint8_t*)"localhost",9,5000,err,160); zlo_tls_release(h); 
#ifdef __APPLE__
  int alive=fcntl(f,F_GETFD)!=-1; // hung up there (see the shim), but still the caller's to close
#else
  int alive=write(f,"x",1)==1;
#endif
  close(f);
  printf("whole %d  cut off %d  closed under a reader %d  wrong %d  socket kept after release %d\n",good,cut,stale,bad,alive); return bad||!alive; }
