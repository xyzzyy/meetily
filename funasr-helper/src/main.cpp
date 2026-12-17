// Meetily's persistent Fun-ASR-Nano helper on the llama.cpp / ggml stack.
//
//   wav(16k mono) -> kaldi fbank -> SAN-M encoder + adaptor (ggml) ->
//   low-frame-rate audio embeds -> [prefix tokens | audio embeds | suffix tokens]
//   -> Qwen3 LLM (llama.cpp) -> transcription.
//
// This is the whisper.cpp-style native path: no Python at runtime.
// Meetily supplies 16 kHz mono float PCM over a versioned stdin/stdout protocol.

#include "ggml.h"
#include "ggml-cpu.h"
#include "ggml-alloc.h"
#include "ggml-backend.h"
#include "gguf.h"
#include "llama.h"
#include "audio_embeddings.h"

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

#include <utility>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif

#include <thread>

// Encoder threads: the host's cores, capped at 8 so small machines aren't
// oversubscribed. The decoder keeps llama.cpp's default: it generates one
// token at a time, and 8 threads measured about 12% slower than the default
// on Apple Silicon.
static int helper_threads() {
    unsigned n = std::thread::hardware_concurrency();
    return n == 0 ? 4 : static_cast<int>(n > 8 ? 8 : n);
}

// ======================= kaldi fbank + LFR =======================
static constexpr int FS = 16000, WINLEN = 400, SHIFT = 160, NFFT = 512, NBIN = NFFT / 2 + 1;
static constexpr int NMEL = 80, LFR_M = 7, LFR_N = 6;
static constexpr float PREEMPH = 0.97f, LOWF = 20.0f, HIGHF = 8000.0f;
static inline float mel(float f) { return 1127.0f * logf(1.0f + f / 700.0f); }

struct FbankTables {
    float win[WINLEN];
    int bitrev[NFFT];
    float tw_re[NFFT];
    float tw_im[NFFT];
    int mel_start[NMEL];
    int mel_end[NMEL];
    float mel_w[NMEL][NBIN];

    FbankTables() {
        for (int i = 0; i < WINLEN; ++i) {
            win[i] = 0.54f - 0.46f * cosf(2.0f * static_cast<float>(M_PI) * i / (WINLEN - 1));
        }
        for (int i = 0; i < NFFT; ++i) {
            int j = 0;
            for (int b = 1, r = NFFT >> 1; b < NFFT; b <<= 1, r >>= 1) {
                if (i & b) j |= r;
            }
            bitrev[i] = j;
        }
        for (int len = 2; len <= NFFT; len <<= 1) {
            int half = len >> 1;
            double ang = -2.0 * M_PI / len;
            for (int k = 0; k < half; ++k) {
                tw_re[half + k] = static_cast<float>(cos(ang * k));
                tw_im[half + k] = static_cast<float>(sin(ang * k));
            }
        }
        const float bw = static_cast<float>(FS) / NFFT;
        const float ml = mel(LOWF), mh = mel(HIGHF), dm = (mh - ml) / (NMEL + 1);
        for (int m = 0; m < NMEL; ++m) {
            float L = ml + m * dm, C = ml + (m + 1) * dm, R = ml + (m + 2) * dm;
            int first = NBIN, last = 0;
            for (int k = 0; k < NBIN; ++k) {
                float mf = mel(bw * k);
                float w = (mf > L && mf < R) ? (mf <= C ? (mf - L) / (C - L) : (R - mf) / (R - C)) : 0.0f;
                mel_w[m][k] = w;
                if (w > 0.0f) {
                    if (k < first) first = k;
                    last = k + 1;
                }
            }
            mel_start[m] = first;
            mel_end[m] = last;
        }
    }
};

static const FbankTables & fbank_tables() {
    static const FbankTables tables;
    return tables;
}

static void fft_inplace(float * re, float * im, const FbankTables & tbl) {
    for (int i = 0; i < NFFT; ++i) {
        int j = tbl.bitrev[i];
        if (i < j) {
            std::swap(re[i], re[j]);
            std::swap(im[i], im[j]);
        }
    }
    for (int len = 2; len <= NFFT; len <<= 1) {
        int half = len >> 1;
        const float * wr = tbl.tw_re + half;
        const float * wi = tbl.tw_im + half;
        for (int i = 0; i < NFFT; i += len) {
            for (int k = 0; k < half; ++k) {
                float ur = re[i + k], ui = im[i + k];
                float xr = re[i + k + half], xi = im[i + k + half];
                float vr = xr * wr[k] - xi * wi[k];
                float vi = xr * wi[k] + xi * wr[k];
                re[i + k] = ur + vr;
                im[i + k] = ui + vi;
                re[i + k + half] = ur - vr;
                im[i + k + half] = ui - vi;
            }
        }
    }
}

// returns [T x 560] row-major, sets T
static std::vector<float> compute_fbank(const std::vector<float> & wav, int & T_out) {
    const FbankTables & tbl = fbank_tables();
    const int N = static_cast<int>(wav.size());
    const int T = (N - WINLEN) / SHIFT + 1;
    std::vector<float> feat(static_cast<size_t>(T) * NMEL);
    float re[NFFT], im[NFFT], fr[WINLEN], power[NBIN];
    constexpr float fl = 1.1920929e-07f;
    for (int t = 0; t < T; ++t) {
        const float * s = wav.data() + t * SHIFT;
        double mn = 0.0;
        for (int i = 0; i < WINLEN; ++i) mn += s[i] * 32768.0;
        const float mean = static_cast<float>(mn / WINLEN);
        for (int i = 0; i < WINLEN; ++i) fr[i] = s[i] * 32768.0f - mean;
        for (int i = WINLEN - 1; i > 0; --i) fr[i] -= PREEMPH * fr[i - 1];
        fr[0] -= PREEMPH * fr[0];
        for (int i = 0; i < WINLEN; ++i) { re[i] = fr[i] * tbl.win[i]; im[i] = 0.0f; }
        for (int i = WINLEN; i < NFFT; ++i) { re[i] = 0.0f; im[i] = 0.0f; }
        fft_inplace(re, im, tbl);
        for (int k = 0; k < NBIN; ++k) power[k] = re[k] * re[k] + im[k] * im[k];
        float * dst = feat.data() + static_cast<size_t>(t) * NMEL;
        for (int m = 0; m < NMEL; ++m) {
            float e = 0.0f;
            const float * mw = tbl.mel_w[m];
            for (int k = tbl.mel_start[m]; k < tbl.mel_end[m]; ++k) {
                e += mw[k] * power[k];
            }
            dst[m] = logf(e > fl ? e : fl);
        }
    }
    // LFR without copying intermediate frames
    const int pad = (LFR_M - 1) / 2;
    const int T_lfr = (T + LFR_N - 1) / LFR_N;
    const int D = LFR_M * NMEL;
    std::vector<float> out(static_cast<size_t>(T_lfr) * D);
    for (int i = 0; i < T_lfr; ++i) {
        for (int j = 0; j < LFR_M; ++j) {
            int src_t = i * LFR_N + j - pad;
            if (src_t < 0) src_t = 0;
            else if (src_t >= T) src_t = T - 1;
            memcpy(
                &out[static_cast<size_t>(i) * D + j * NMEL],
                &feat[static_cast<size_t>(src_t) * NMEL],
                NMEL * sizeof(float)
            );
        }
    }
    T_out = T_lfr;
    return out;
}

// ======================= ggml SAN-M encoder + adaptor =======================
struct cfg { int d_model=512,n_head=4,num_blocks=50,tp_blocks=20,kernel=11,adp_llm=1024,adp_layers=2,adp_head=8; };
struct SanmLayerPtrs {
    ggml_tensor * norm1_w, * norm1_b;
    ggml_tensor * qkv_w, * qkv_b, * fsmn_w, * out_w, * out_b;
    ggml_tensor * norm2_w, * norm2_b;
    ggml_tensor * ff1_w, * ff1_b, * ff2_w, * ff2_b;
};
struct AdpLayerPtrs {
    ggml_tensor * norm1_w, * norm1_b;
    ggml_tensor * q_w, * q_b, * k_w, * k_b, * v_w, * v_b, * out_w, * out_b;
    ggml_tensor * norm2_w, * norm2_b;
    ggml_tensor * ff1_w, * ff1_b, * ff2_w, * ff2_b;
};
struct enc_model {
    cfg c;
    ggml_context * ctx_w = nullptr;
    SanmLayerPtrs enc0{};
    std::vector<SanmLayerPtrs> encoders;
    ggml_tensor * after_norm_w = nullptr, * after_norm_b = nullptr;
    std::vector<SanmLayerPtrs> tp_encoders;
    ggml_tensor * tp_norm_w = nullptr, * tp_norm_b = nullptr;
    ggml_tensor * adp_l1_w = nullptr, * adp_l1_b = nullptr;
    ggml_tensor * adp_l2_w = nullptr, * adp_l2_b = nullptr;
    std::vector<AdpLayerPtrs> adp_blocks;
    std::vector<float> posenc_cache;
    int posenc_T = 0;
    int posenc_depth = 0;
};
static const float LN_EPS=1e-5f;
static bool load_enc(const char*p, enc_model&m){
    gguf_init_params gp={false,&m.ctx_w}; gguf_context*g=gguf_init_from_file(p,gp); if(!g)return false;
    auto rd=[&](const char*k,int d){int i=gguf_find_key(g,k);return i<0?d:(int)gguf_get_val_u32(g,i);};
    m.c.d_model=rd("funasr.enc.output_size",512); m.c.n_head=rd("funasr.enc.attention_heads",4);
    m.c.num_blocks=rd("funasr.enc.num_blocks",50); m.c.tp_blocks=rd("funasr.enc.tp_blocks",20);
    m.c.kernel=rd("funasr.enc.kernel_size",11); m.c.adp_llm=rd("funasr.adp.llm_dim",1024);
    m.c.adp_layers=rd("funasr.adp.n_layer",2); m.c.adp_head=rd("funasr.adp.attention_heads",8);
    std::map<std::string,ggml_tensor*> by_name;
    int n=gguf_get_n_tensors(g);
    for(int i=0;i<n;i++){const char*nm=gguf_get_tensor_name(g,i);by_name[nm]=ggml_get_tensor(m.ctx_w,nm);}
    gguf_free(g);
    auto req=[&](const std::string&nm)->ggml_tensor*{
        auto it=by_name.find(nm);
        if(it==by_name.end()){fprintf(stderr,"missing %s\n",nm.c_str());exit(1);}
        return it->second;
    };
    auto resolve_sanm=[&](const std::string&pref)->SanmLayerPtrs{
        return {
            req(pref+"norm1.weight"), req(pref+"norm1.bias"),
            req(pref+"self_attn.linear_q_k_v.weight"), req(pref+"self_attn.linear_q_k_v.bias"),
            req(pref+"self_attn.fsmn_block.weight"),
            req(pref+"self_attn.linear_out.weight"), req(pref+"self_attn.linear_out.bias"),
            req(pref+"norm2.weight"), req(pref+"norm2.bias"),
            req(pref+"feed_forward.w_1.weight"), req(pref+"feed_forward.w_1.bias"),
            req(pref+"feed_forward.w_2.weight"), req(pref+"feed_forward.w_2.bias"),
        };
    };
    auto resolve_adp=[&](const std::string&pref)->AdpLayerPtrs{
        return {
            req(pref+"norm1.weight"), req(pref+"norm1.bias"),
            req(pref+"self_attn.linear_q.weight"), req(pref+"self_attn.linear_q.bias"),
            req(pref+"self_attn.linear_k.weight"), req(pref+"self_attn.linear_k.bias"),
            req(pref+"self_attn.linear_v.weight"), req(pref+"self_attn.linear_v.bias"),
            req(pref+"self_attn.linear_out.weight"), req(pref+"self_attn.linear_out.bias"),
            req(pref+"norm2.weight"), req(pref+"norm2.bias"),
            req(pref+"feed_forward.w_1.weight"), req(pref+"feed_forward.w_1.bias"),
            req(pref+"feed_forward.w_2.weight"), req(pref+"feed_forward.w_2.bias"),
        };
    };
    m.enc0 = resolve_sanm("audio_encoder.encoders0.0.");
    m.encoders.reserve(m.c.num_blocks - 1);
    for(int i=0;i<m.c.num_blocks-1;i++) m.encoders.push_back(resolve_sanm("audio_encoder.encoders."+std::to_string(i)+"."));
    m.after_norm_w = req("audio_encoder.after_norm.weight");
    m.after_norm_b = req("audio_encoder.after_norm.bias");
    m.tp_encoders.reserve(m.c.tp_blocks);
    for(int i=0;i<m.c.tp_blocks;i++) m.tp_encoders.push_back(resolve_sanm("audio_encoder.tp_encoders."+std::to_string(i)+"."));
    m.tp_norm_w = req("audio_encoder.tp_norm.weight");
    m.tp_norm_b = req("audio_encoder.tp_norm.bias");
    m.adp_l1_w = req("audio_adaptor.linear1.weight");
    m.adp_l1_b = req("audio_adaptor.linear1.bias");
    m.adp_l2_w = req("audio_adaptor.linear2.weight");
    m.adp_l2_b = req("audio_adaptor.linear2.bias");
    m.adp_blocks.reserve(m.c.adp_layers);
    for(int i=0;i<m.c.adp_layers;i++) m.adp_blocks.push_back(resolve_adp("audio_adaptor.blocks."+std::to_string(i)+"."));
    return true;
}
static ggml_tensor* lin(ggml_context*c,ggml_tensor*w,ggml_tensor*b,ggml_tensor*x){auto y=ggml_mul_mat(c,w,x);return b?ggml_add(c,y,b):y;}
static ggml_tensor* lnorm(ggml_context*c,ggml_tensor*x,ggml_tensor*g,ggml_tensor*b){return ggml_add(c,ggml_mul(c,ggml_norm(c,x,LN_EPS),g),b);}
static ggml_tensor* sanm_layer(ggml_context*c,const cfg&cf,const SanmLayerPtrs&L,ggml_tensor*x,int T,bool res){
    const int D=cf.d_model,H=cf.n_head,dk=D/H,K=cf.kernel,pad=(K-1)/2;
    auto r=x; auto h=lnorm(c,x,L.norm1_w,L.norm1_b);
    ggml_tensor*qkv=lin(c,L.qkv_w,L.qkv_b,h); size_t nb1=qkv->nb[1];
    ggml_tensor*q=ggml_cont(c,ggml_view_2d(c,qkv,D,T,nb1,0));
    ggml_tensor*k=ggml_cont(c,ggml_view_2d(c,qkv,D,T,nb1,(size_t)D*sizeof(float)));
    ggml_tensor*v=ggml_cont(c,ggml_view_2d(c,qkv,D,T,nb1,(size_t)2*D*sizeof(float)));
    ggml_tensor*vp=ggml_pad_ext(c,v,0,0,pad,pad,0,0,0,0); ggml_tensor*fsmn=v;
    for(int j=0;j<K;j++){auto sl=ggml_view_2d(c,vp,D,T,vp->nb[1],(size_t)j*vp->nb[1]);
        auto wj=ggml_view_1d(c,L.fsmn_w,D,(size_t)j*L.fsmn_w->nb[1]); fsmn=ggml_add(c,fsmn,ggml_mul(c,ggml_cont(c,sl),wj));}
    q=ggml_permute(c,ggml_reshape_3d(c,q,dk,H,T),0,2,1,3); k=ggml_permute(c,ggml_reshape_3d(c,k,dk,H,T),0,2,1,3);
    ggml_tensor*vh=ggml_cont(c,ggml_permute(c,ggml_reshape_3d(c,v,dk,H,T),1,2,0,3));
    ggml_tensor*kq=ggml_soft_max(c,ggml_scale(c,ggml_mul_mat(c,k,q),1.0f/sqrtf((float)dk)));
    ggml_tensor*o=ggml_cont_2d(c,ggml_permute(c,ggml_mul_mat(c,vh,kq),0,2,1,3),D,T);
    auto sa=ggml_add(c,lin(c,L.out_w,L.out_b,o),fsmn);
    x=res?ggml_add(c,r,sa):sa; r=x;
    h=lnorm(c,x,L.norm2_w,L.norm2_b);
    h=ggml_relu(c,lin(c,L.ff1_w,L.ff1_b,h));
    h=lin(c,L.ff2_w,L.ff2_b,h);
    return ggml_add(c,r,h);
}
static ggml_tensor* adp_layer(ggml_context*c,const cfg&cf,const AdpLayerPtrs&L,ggml_tensor*x,int T){
    const int D=cf.adp_llm,H=cf.adp_head,dk=D/H; auto r=x;
    auto h=lnorm(c,x,L.norm1_w,L.norm1_b);
    auto q=ggml_permute(c,ggml_reshape_3d(c,lin(c,L.q_w,L.q_b,h),dk,H,T),0,2,1,3);
    auto k=ggml_permute(c,ggml_reshape_3d(c,lin(c,L.k_w,L.k_b,h),dk,H,T),0,2,1,3);
    auto vh=ggml_cont(c,ggml_permute(c,ggml_reshape_3d(c,lin(c,L.v_w,L.v_b,h),dk,H,T),1,2,0,3));
    auto kq=ggml_soft_max(c,ggml_scale(c,ggml_mul_mat(c,k,q),1.0f/sqrtf((float)dk)));
    auto o=ggml_cont_2d(c,ggml_permute(c,ggml_mul_mat(c,vh,kq),0,2,1,3),D,T);
    x=ggml_add(c,r,lin(c,L.out_w,L.out_b,o)); r=x;
    h=lnorm(c,x,L.norm2_w,L.norm2_b);
    h=ggml_relu(c,lin(c,L.ff1_w,L.ff1_b,h));
    h=lin(c,L.ff2_w,L.ff2_b,h);
    return ggml_add(c,r,h);
}
static void add_posenc(enc_model & m, std::vector<float> & x, int T, int depth) {
    if (m.posenc_depth != depth || m.posenc_T < T) {
        m.posenc_depth = depth;
        m.posenc_T = T;
        m.posenc_cache.resize(static_cast<size_t>(T) * depth);
        const int half = depth / 2;
        const double inc = log(10000.0) / (half - 1.0);
        std::vector<double> inv(half);
        for (int i = 0; i < half; ++i) inv[i] = exp(i * -inc);
        for (int t = 0; t < T; ++t) {
            double pos = t + 1;
            float * row = m.posenc_cache.data() + static_cast<size_t>(t) * depth;
            for (int i = 0; i < half; ++i) {
                double st = pos * inv[i];
                row[i] = static_cast<float>(sin(st));
                row[half + i] = static_cast<float>(cos(st));
            }
        }
    }
    const size_t total = static_cast<size_t>(T) * depth;
    for (size_t i = 0; i < total; ++i) x[i] += m.posenc_cache[i];
}
// fbank [T x F] -> adaptor out [T x adp_llm] row-major
static std::vector<float> run_encoder(
    enc_model & m, ggml_backend_t be, ggml_gallocr_t ga,
    std::vector<float> & fbank, int T, int F, int & Dout
) {
    const float sc = sqrtf(static_cast<float>(m.c.d_model));
    for (auto & v : fbank) v *= sc;
    add_posenc(m, fbank, T, F);
    ggml_init_params cp = { static_cast<size_t>(64) * 1024 * 1024, nullptr, true };
    ggml_context * c = ggml_init(cp);
    ggml_tensor * inp = ggml_new_tensor_2d(c, GGML_TYPE_F32, F, T); ggml_set_input(inp);
    ggml_tensor * x = sanm_layer(c, m.c, m.enc0, inp, T, false);
    for (const auto & L : m.encoders) x = sanm_layer(c, m.c, L, x, T, true);
    x = lnorm(c, x, m.after_norm_w, m.after_norm_b);
    for (const auto & L : m.tp_encoders) x = sanm_layer(c, m.c, L, x, T, true);
    x = lnorm(c, x, m.tp_norm_w, m.tp_norm_b);
    x = ggml_relu(c, lin(c, m.adp_l1_w, m.adp_l1_b, x));
    x = lin(c, m.adp_l2_w, m.adp_l2_b, x);
    for (const auto & L : m.adp_blocks) x = adp_layer(c, m.c, L, x, T);
    ggml_set_output(x);
    ggml_cgraph * gf = ggml_new_graph_custom(c, 32768, false);
    ggml_build_forward_expand(gf, x);
    ggml_gallocr_alloc_graph(ga, gf);
    ggml_backend_tensor_set(inp, fbank.data(), 0, ggml_nbytes(inp));
    ggml_backend_graph_compute(be, gf);
    Dout = static_cast<int>(x->ne[0]);
    std::vector<float> out(static_cast<size_t>(Dout) * T);
    ggml_backend_tensor_get(x, out.data(), 0, ggml_nbytes(x));
    ggml_free(c);
    return out;
}

// ======================= LLM (llama.cpp) =======================
static int decode_batch(llama_context*ctx,int n,llama_token*tok,float*embd,int n_embd,int&n_past,bool last_logits){
    (void)n_embd;
    if (n == 1) {
        llama_pos pos = n_past;
        int32_t nsid = 1;
        llama_seq_id s0 = 0;
        llama_seq_id * sid = &s0;
        int8_t lg = last_logits ? 1 : 0;
        llama_batch b = { 1, tok, embd, &pos, &nsid, &sid, &lg };
        int r = llama_decode(ctx, b);
        n_past += 1;
        return r;
    }
    std::vector<llama_pos> pos(n); std::vector<int32_t> nsid(n,1);
    llama_seq_id s0 = 0; std::vector<llama_seq_id*> sid(n, &s0); std::vector<int8_t> lg(n,0);
    for(int i=0;i<n;i++){pos[i]=n_past+i;}
    if(last_logits) lg[n-1]=1;
    llama_batch b={n,tok,embd,pos.data(),nsid.data(),sid.data(),lg.data()};
    int r=llama_decode(ctx,b); n_past+=n; return r;
}

static constexpr uint16_t PROTOCOL_VERSION = 1;
static constexpr uint16_t OP_TRANSCRIBE = 1;
static constexpr uint16_t OP_PING = 2;
static constexpr uint16_t OP_SHUTDOWN = 3;
static constexpr uint32_t MAX_SAMPLES = 30 * 16000;

static bool read_exact(void * data, size_t size) {
    return size == 0 || fread(data, 1, size, stdin) == size;
}

static bool write_exact(const void * data, size_t size) {
    return size == 0 || fwrite(data, 1, size, stdout) == size;
}

template<typename T>
static bool read_le(T & value) {
    unsigned char bytes[sizeof(T)];
    if (!read_exact(bytes, sizeof(T))) return false;
    value = 0;
    for (size_t i = 0; i < sizeof(T); ++i) {
        value |= static_cast<T>(bytes[i]) << (8 * i);
    }
    return true;
}

template<typename T>
static bool write_le(T value) {
    unsigned char bytes[sizeof(T)];
    for (size_t i = 0; i < sizeof(T); ++i) {
        bytes[i] = static_cast<unsigned char>((value >> (8 * i)) & 0xff);
    }
    return write_exact(bytes, sizeof(T));
}

static bool write_response(uint64_t request_id, uint16_t status,
                           const std::string & text, const std::string & error) {
    if (!write_exact("MFAR", 4) ||
        !write_le<uint16_t>(PROTOCOL_VERSION) ||
        !write_le<uint16_t>(status) ||
        !write_le<uint64_t>(request_id) ||
        !write_le<uint32_t>(static_cast<uint32_t>(text.size())) ||
        !write_le<uint32_t>(static_cast<uint32_t>(error.size())) ||
        !write_exact(text.data(), text.size()) ||
        !write_exact(error.data(), error.size())) {
        return false;
    }
    return fflush(stdout) == 0;
}

struct runtime {
    enc_model encoder;
    ggml_backend_t enc_be = nullptr;
    ggml_gallocr_t enc_ga = nullptr;
    llama_model * model = nullptr;
    llama_context * context = nullptr;
    llama_sampler * sampler = nullptr;
    const llama_vocab * vocab = nullptr;
    std::vector<llama_token> pre_default;
    std::vector<llama_token> pre_en;
    std::vector<llama_token> pre_ja;
    std::vector<llama_token> suf;

    ~runtime() {
        if (sampler) llama_sampler_free(sampler);
        if (context) llama_free(context);
        if (model) llama_model_free(model);
        if (enc_ga) ggml_gallocr_free(enc_ga);
        if (enc_be) ggml_backend_free(enc_be);
        if (encoder.ctx_w) ggml_free(encoder.ctx_w);
    }

    bool load(const std::string & encoder_path, const std::string & decoder_path) {
        ggml_time_init();
        if (!load_enc(encoder_path.c_str(), encoder)) {
            fprintf(stderr, "failed to load FUN-ASR encoder\n");
            return false;
        }
        enc_be = ggml_backend_cpu_init();
        if (!enc_be) {
            fprintf(stderr, "failed to initialize FUN-ASR encoder backend\n");
            return false;
        }
        ggml_backend_cpu_set_n_threads(enc_be, helper_threads());
        enc_ga = ggml_gallocr_new(ggml_backend_cpu_buffer_type());
        if (!enc_ga) {
            fprintf(stderr, "failed to initialize FUN-ASR encoder allocator\n");
            return false;
        }
        ggml_backend_load_all();
        llama_model_params model_params = llama_model_default_params();
        model_params.n_gpu_layers = 0;
        model = llama_model_load_from_file(decoder_path.c_str(), model_params);
        if (!model) {
            fprintf(stderr, "failed to load FUN-ASR decoder\n");
            return false;
        }
        vocab = llama_model_get_vocab(model);
        llama_context_params context_params = llama_context_default_params();
        context_params.n_ctx = 2048;
        context_params.n_batch = 2048;
        context_params.n_ubatch = 2048;
        context = llama_init_from_model(model, context_params);
        if (!context) {
            fprintf(stderr, "failed to create FUN-ASR llama context\n");
            return false;
        }
        sampler = llama_sampler_chain_init(llama_sampler_chain_default_params());
        llama_sampler_chain_add(sampler, llama_sampler_init_greedy());

        const std::string base =
            "<|im_start|>system\nYou are a helpful assistant.<|im_end|>\n"
            "<|im_start|>user\n";
        pre_default = tokenize(base + "语音转写：");
        pre_en = tokenize(base + "Speech transcription: ");
        pre_ja = tokenize(base + "音声を書き起こしてください：");
        suf = tokenize("<|im_end|>\n<|im_start|>assistant\n");
        return true;
    }

    std::vector<llama_token> tokenize(const std::string & text) const {
        int count = -llama_tokenize(
            vocab, text.data(), static_cast<int32_t>(text.size()),
            nullptr, 0, false, true);
        std::vector<llama_token> tokens(static_cast<size_t>(count));
        llama_tokenize(
            vocab, text.data(), static_cast<int32_t>(text.size()),
            tokens.data(), count, false, true);
        return tokens;
    }

    std::string transcribe(const std::vector<float> & audio, const std::string & language) {
        if (audio.size() < WINLEN) {
            return {};
        }
        // The upstream Nano runtime uses the Chinese instruction as its
        // language-neutral/default transcription prompt.
        std::vector<llama_token> & pre =
            (language == "en") ? pre_en : (language == "ja" ? pre_ja : pre_default);

        int frames = 0;
        auto fbank = compute_fbank(audio, frames);
        int embedding_size = 0;
        auto embeddings = run_encoder(encoder, enc_be, enc_ga, fbank, frames, 560, embedding_size);
        const int audio_tokens = funasr_audio_tokens(
            frames, embeddings.size(), embedding_size, llama_model_n_embd(model));

        llama_memory_clear(llama_get_memory(context), true);
        llama_sampler_reset(sampler);
        int past = 0;
        if (decode_batch(context, static_cast<int>(pre.size()), pre.data(),
                         nullptr, 0, past, false) != 0 ||
            decode_batch(context, audio_tokens, nullptr, embeddings.data(),
                         embedding_size, past, false) != 0 ||
            decode_batch(context, static_cast<int>(suf.size()), suf.data(),
                         nullptr, 0, past, true) != 0) {
            throw std::runtime_error("FUN-ASR prompt decoding failed");
        }

        std::string text;
        llama_token token = llama_sampler_sample(sampler, context, -1);
        for (int i = 0; i < 512; ++i) {
            if (llama_vocab_is_eog(vocab, token)) break;
            char buffer[256];
            int length = llama_token_to_piece(
                vocab, token, buffer, sizeof(buffer), 0, true);
            if (length > 0) text.append(buffer, static_cast<size_t>(length));
            if (decode_batch(context, 1, &token, nullptr, 0, past, true) != 0) {
                throw std::runtime_error("FUN-ASR token decoding failed");
            }
            token = llama_sampler_sample(sampler, context, -1);
        }
        return text;
    }
};

int main(int argc, char ** argv) {
#ifdef _WIN32
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
#endif
    std::string encoder_path;
    std::string decoder_path;
    for (int i = 1; i < argc; ++i) {
        if (!strcmp(argv[i], "--encoder") && i + 1 < argc) {
            encoder_path = argv[++i];
        } else if (!strcmp(argv[i], "--decoder") && i + 1 < argc) {
            decoder_path = argv[++i];
        } else {
            fprintf(stderr, "usage: %s --encoder encoder.gguf --decoder decoder.gguf\n", argv[0]);
            return 2;
        }
    }
    if (encoder_path.empty() || decoder_path.empty()) {
        fprintf(stderr, "missing --encoder or --decoder\n");
        return 2;
    }

    runtime engine;
    if (!engine.load(encoder_path, decoder_path)) return 1;
    fprintf(stderr, "FUN-ASR helper ready\n");

    for (;;) {
        char magic[4];
        if (!read_exact(magic, sizeof(magic))) break;
        uint16_t version = 0;
        uint16_t opcode = 0;
        uint64_t request_id = 0;
        uint32_t sample_rate = 0;
        uint16_t language_length = 0;
        uint32_t sample_count = 0;
        if (memcmp(magic, "MFAS", 4) != 0 ||
            !read_le<uint16_t>(version) ||
            !read_le<uint16_t>(opcode) ||
            !read_le<uint64_t>(request_id) ||
            !read_le<uint32_t>(sample_rate) ||
            !read_le<uint16_t>(language_length) ||
            !read_le<uint32_t>(sample_count)) {
            break;
        }
        if (version != PROTOCOL_VERSION) {
            write_response(request_id, 1, {}, "unsupported protocol version");
            break;
        }
        if (language_length > 64 || sample_count > MAX_SAMPLES) {
            write_response(request_id, 1, {}, "request exceeds size limits");
            break;
        }
        std::string language(language_length, '\0');
        std::vector<float> audio(sample_count);
        if (!read_exact(language.data(), language.size()) ||
            !read_exact(audio.data(), audio.size() * sizeof(float))) {
            break;
        }

        if (opcode == OP_PING) {
            if (!write_response(request_id, 0, "pong", {})) break;
        } else if (opcode == OP_SHUTDOWN) {
            write_response(request_id, 0, {}, {});
            break;
        } else if (opcode == OP_TRANSCRIBE) {
            if (sample_rate != 16000) {
                if (!write_response(request_id, 1, {}, "sample rate must be 16000 Hz")) break;
                continue;
            }
            try {
                const int64_t started = ggml_time_us();
                std::string text = engine.transcribe(audio, language);
                fprintf(stderr, "[request %llu] %.2fs\n",
                        static_cast<unsigned long long>(request_id),
                        (ggml_time_us() - started) / 1e6);
                if (!write_response(request_id, 0, text, {})) break;
            } catch (const std::exception & error) {
                if (!write_response(request_id, 1, {}, error.what())) break;
            }
        } else {
            if (!write_response(request_id, 1, {}, "unknown operation")) break;
        }
    }
    return 0;
}
