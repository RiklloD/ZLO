#include "ZloBridgeSubsystem.h"

#include "Camera/PlayerCameraManager.h"
#include "Dom/JsonObject.h"
#include "Engine/GameViewportClient.h"
#include "Engine/World.h"
#include "EngineUtils.h"
#include "GameFramework/Pawn.h"
#include "GameFramework/PlayerController.h"
#include "HttpModule.h"
#include "IImageWrapper.h"
#include "IImageWrapperModule.h"
#include "Interfaces/IHttpResponse.h"
#include "Kismet/GameplayStatics.h"
#include "Misc/FileHelper.h"
#include "Misc/Paths.h"
#include "Modules/ModuleManager.h"
#include "Serialization/JsonSerializer.h"
#include "Serialization/JsonWriter.h"

IMPLEMENT_MODULE(FDefaultModuleImpl, ZloBridge)

namespace
{
    using FObject = TSharedPtr<FJsonObject>;
    FObject Read(const FString& Text) { FObject Out; FJsonSerializer::Deserialize(TJsonReaderFactory<>::Create(Text), Out); return Out; }
    FString Write(const FObject& O) { FString Out; auto W = TJsonWriterFactory<TCHAR, TCondensedJsonPrintPolicy<TCHAR>>::Create(&Out); FJsonSerializer::Serialize(O.ToSharedRef(), W); return Out; }
    TSharedPtr<FJsonValue> Num(double V) { return MakeShared<FJsonValueNumber>(FMath::RoundToDouble(V * 1000) / 1000); }
    TSharedPtr<FJsonValue> Of(const FObject& O) { return O ? TSharedPtr<FJsonValue>(MakeShared<FJsonValueObject>(O)) : MakeShared<FJsonValueNull>(); }
    TArray<TSharedPtr<FJsonValue>> Three(const FVector& V) { return { Num(V.X), Num(V.Y), Num(V.Z) }; }
}

void UZloBridgeSubsystem::Initialize(FSubsystemCollectionBase& Collection)
{
    Super::Initialize(Collection);
#if !UE_BUILD_SHIPPING
    FString Text;
    if (!FFileHelper::LoadFileToString(Text, *(FPaths::ProjectDir() / TEXT("zlo/local/link.json")))) return;
    const FObject Given = Read(Text);
    if (!Given || !Given->TryGetStringField(TEXT("link"), Url) || !Given->TryGetStringField(TEXT("key"), Key)) return;
    // Only this computer: the link carries the game's whole state.
    bLinked = !Key.IsEmpty() && Url.StartsWith(TEXT("http://127.0.0.1:"));
    if (!bLinked) return;
    const FObject Hello = MakeShared<FJsonObject>();
    Hello->SetStringField(TEXT("t"), TEXT("hello"));
    Hello->SetStringField(TEXT("engine"), TEXT("unreal"));
    Hello->SetStringField(TEXT("name"), FApp::GetProjectName());
    Hello->SetStringField(TEXT("schema"), TEXT("unreal"));
    TArray<TSharedPtr<FJsonValue>> Caps;
    for (const TCHAR* C : { TEXT("pause"), TEXT("step"), TEXT("pick"), TEXT("entities"), TEXT("tune"), TEXT("snapshot"), TEXT("restore"), TEXT("scene") }) Caps.Add(MakeShared<FJsonValueString>(C));
    Hello->SetArrayField(TEXT("caps"), Caps);
    Say(Hello);
    Listen();
#endif
}

void UZloBridgeSubsystem::Deinitialize() { bLinked = false; Super::Deinitialize(); }

TMap<FString, UZloBridgeSubsystem::FTune>& UZloBridgeSubsystem::Tunes() { static TMap<FString, FTune> All; return All; }

float UZloBridgeSubsystem::Tune(const FString& Name, float Value)
{
    if (const FTune* T = Tunes().Find(Name)) return T->Value;
    const float Size = FMath::IsNearlyZero(Value) ? 1.f : FMath::Abs(Value);
    Tunes().Add(Name, { Value, Value, Value < 0 ? -Size * 3 : 0.f, Size * 3 });
    return Value;
}

void UZloBridgeSubsystem::Event(const UObject* Context, const FString& Kind, const FString& Text)
{
    const UGameInstance* Game = UGameplayStatics::GetGameInstance(Context);
    UZloBridgeSubsystem* Self = Game ? Game->GetSubsystem<UZloBridgeSubsystem>() : nullptr;
    if (!Self || !Self->bLinked) return;
    const FObject E = MakeShared<FJsonObject>();
    E->SetStringField(TEXT("t"), TEXT("event")); E->SetNumberField(TEXT("at"), Self->At());
    E->SetStringField(TEXT("kind"), Kind); E->SetStringField(TEXT("text"), Text); E->SetStringField(TEXT("level"), TEXT("info"));
    Self->Say(E);
}

void UZloBridgeSubsystem::Say(const FObject& Message) { Queue.Add(Message); if (Queue.Num() > 4000) Queue.RemoveAt(0, 1000); }

void UZloBridgeSubsystem::Flush()
{
    if (bSending || Queue.Num() == 0) return;
    bSending = true;
    TArray<TSharedPtr<FJsonValue>> Up;
    for (const FObject& M : Queue) Up.Add(Of(M));
    Queue.Reset();
    const FObject Body = MakeShared<FJsonObject>();
    Body->SetStringField(TEXT("key"), Key); Body->SetArrayField(TEXT("up"), Up);
    const auto Request = FHttpModule::Get().CreateRequest();
    Request->SetURL(Url); Request->SetVerb(TEXT("POST")); Request->SetHeader(TEXT("Content-Type"), TEXT("text/plain"));
    Request->SetContentAsString(Write(Body));
    Request->OnProcessRequestComplete().BindWeakLambda(this, [this](FHttpRequestPtr, FHttpResponsePtr R, bool) { bSending = false; if (R && R->GetResponseCode() == 410) bLinked = false; });
    Request->ProcessRequest();
}

void UZloBridgeSubsystem::Listen()
{
    if (!bLinked) return;
    const auto Request = FHttpModule::Get().CreateRequest();
    Request->SetURL(Url); Request->SetVerb(TEXT("POST")); Request->SetHeader(TEXT("Content-Type"), TEXT("text/plain"));
    Request->SetContentAsString(FString::Printf(TEXT("{\"key\":\"%s\",\"wait_ms\":18000}"), *Key));
    Request->OnProcessRequestComplete().BindWeakLambda(this, [this](FHttpRequestPtr, FHttpResponsePtr R, bool bDone)
    {
        if (R && R->GetResponseCode() == 410) { bLinked = false; return; }
        const FObject Said = bDone && R ? Read(R->GetContentAsString()) : nullptr;
        const TArray<TSharedPtr<FJsonValue>>* Down = nullptr;
        if (Said && Said->TryGetArrayField(TEXT("down"), Down)) for (const auto& D : *Down) Obey(D->AsObject());
        if (bDone) Listen(); else Due.Add({ Frame + 60, [this] { Listen(); } });
    });
    Request->ProcessRequest();
}

void UZloBridgeSubsystem::Answer(int64 Id, const TSharedPtr<FJsonValue>& Value, const FString& Why)
{
    if (Id < 0) return;
    const FObject R = MakeShared<FJsonObject>();
    R->SetStringField(TEXT("t"), TEXT("reply")); R->SetNumberField(TEXT("id"), Id); R->SetBoolField(TEXT("ok"), Why.IsEmpty());
    R->SetField(TEXT("value"), Value ? Value : MakeShared<FJsonValueNull>());
    if (!Why.IsEmpty()) R->SetStringField(TEXT("error"), Why);
    Say(R);
}

UZloBridgeSubsystem::FObject UZloBridgeSubsystem::Now() const
{
    const FObject N = MakeShared<FJsonObject>();
    const UWorld* World = GetWorld();
    N->SetBoolField(TEXT("paused"), World && UGameplayStatics::IsGamePaused(World)); N->SetNumberField(TEXT("at"), At()); N->SetNumberField(TEXT("frame"), Frame);
    N->SetNumberField(TEXT("speed"), World ? UGameplayStatics::GetGlobalTimeDilation(World) : 1); N->SetStringField(TEXT("scene"), World ? UGameplayStatics::GetCurrentLevelName(World) : TEXT(""));
    return N;
}

void UZloBridgeSubsystem::Hold(bool bOn) { UGameplayStatics::SetGamePaused(GetWorld(), bOn); const FObject S = Now(); S->SetStringField(TEXT("t"), TEXT("status")); Say(S); }

void UZloBridgeSubsystem::TellTunes()
{
    TArray<TSharedPtr<FJsonValue>> List;
    for (const auto& T : Tunes())
    {
        FString Group = TEXT("Game"), Label = T.Key; T.Key.Split(TEXT("/"), &Group, &Label, ESearchCase::CaseSensitive, ESearchDir::FromEnd);
        const FObject P = MakeShared<FJsonObject>();
        P->SetStringField(TEXT("name"), T.Key); P->SetStringField(TEXT("group"), Group); P->SetStringField(TEXT("label"), Label); P->SetStringField(TEXT("kind"), TEXT("number"));
        P->SetNumberField(TEXT("value"), T.Value.Value); P->SetNumberField(TEXT("default"), T.Value.First); P->SetNumberField(TEXT("min"), T.Value.Min); P->SetNumberField(TEXT("max"), T.Value.Max); P->SetNumberField(TEXT("step"), (T.Value.Max - T.Value.Min) / 200);
        List.Add(Of(P));
    }
    const FObject M = MakeShared<FJsonObject>(); M->SetStringField(TEXT("t"), TEXT("params")); M->SetArrayField(TEXT("list"), List); Say(M);
}

TArray<AActor*> UZloBridgeSubsystem::There() const
{
    TArray<AActor*> Named, Pawns;
    for (TActorIterator<AActor> It(GetWorld()); It; ++It) { if (It->ActorHasTag(TEXT("zlo"))) Named.Add(*It); else if (It->IsA<APawn>()) Pawns.Add(*It); }
    return Named.Num() ? Named : Pawns;
}

bool UZloBridgeSubsystem::Box(const AActor* Actor, FBox2D& Out) const
{
    const APlayerController* Player = GetWorld()->GetFirstPlayerController();
    int32 W = 0, H = 0; if (Player) Player->GetViewportSize(W, H);
    if (!W || !H) return false;
    const FBox Bounds = Actor->GetComponentsBoundingBox(); Out = FBox2D(ForceInit);
    for (int32 I = 0; I < 8; I++)
    {
        const FVector Corner(I & 1 ? Bounds.Max.X : Bounds.Min.X, I & 2 ? Bounds.Max.Y : Bounds.Min.Y, I & 4 ? Bounds.Max.Z : Bounds.Min.Z); FVector2D P;
        if (!Player->ProjectWorldLocationToScreen(Corner, P)) return false;
        Out += FVector2D(P.X / W, P.Y / H);
    }
    return true;
}

UZloBridgeSubsystem::FObject UZloBridgeSubsystem::Describe(AActor* Actor) const
{
    const FObject E = MakeShared<FJsonObject>(); FBox2D B(FVector2D::ZeroVector, FVector2D::ZeroVector); Box(Actor, B);
    E->SetStringField(TEXT("id"), FString::FromInt(Actor->GetUniqueID())); E->SetStringField(TEXT("type"), Actor->GetClass()->GetName()); E->SetStringField(TEXT("name"), Actor->GetActorNameOrLabel());
    E->SetArrayField(TEXT("box"), { Num(B.Min.X), Num(B.Min.Y), Num(B.GetSize().X), Num(B.GetSize().Y) });
    const FObject S = MakeShared<FJsonObject>(); S->SetArrayField(TEXT("position"), Three(Actor->GetActorLocation())); S->SetArrayField(TEXT("velocity"), Three(Actor->GetVelocity()));
    int32 Left = 60;
    for (TFieldIterator<FProperty> It(Actor->GetClass(), EFieldIteratorFlags::ExcludeSuper); It && Left > 0; ++It, --Left) { FString V; It->ExportTextItem_InContainer(V, Actor, nullptr, Actor, PPF_None); S->SetStringField(It->GetName(), V.Left(200)); }
    E->SetObjectField(TEXT("state"), S);
    return E;
}

UZloBridgeSubsystem::FObject UZloBridgeSubsystem::Snapshot() const
{
    TArray<AActor*> Kept_; UGameplayStatics::GetAllActorsWithTag(GetWorld(), TEXT("zlo_state"), Kept_);
    if (!Kept_.Num()) return nullptr;
    const FObject Game = MakeShared<FJsonObject>();
    for (AActor* A : Kept_)
    {
        const FObject O = MakeShared<FJsonObject>(); O->SetStringField(TEXT("transform"), A->GetActorTransform().ToString());
        for (TFieldIterator<FProperty> It(A->GetClass()); It; ++It) if (It->HasAnyPropertyFlags(CPF_SaveGame)) { FString V; It->ExportTextItem_InContainer(V, A, nullptr, A, PPF_None); O->SetStringField(It->GetName(), V); }
        Game->SetObjectField(A->GetName(), O);
    }
    const FObject State = MakeShared<FJsonObject>(); State->SetObjectField(TEXT("game"), Game);
    const FObject S = MakeShared<FJsonObject>(); S->SetNumberField(TEXT("at"), At()); S->SetNumberField(TEXT("frame"), Frame); S->SetObjectField(TEXT("state"), State); S->SetStringField(TEXT("hash"), FMD5::HashAnsiString(*Write(Game)));
    return S;
}

void UZloBridgeSubsystem::Load(const FObject& State)
{
    const FObject* Game = nullptr; if (!State || !State->TryGetObjectField(TEXT("game"), Game)) return;
    TArray<AActor*> All; UGameplayStatics::GetAllActorsWithTag(GetWorld(), TEXT("zlo_state"), All);
    for (AActor* A : All)
    {
        const FObject* O = nullptr; if (!(*Game)->TryGetObjectField(A->GetName(), O)) continue;
        FTransform T; if (T.InitFromString((*O)->GetStringField(TEXT("transform")))) A->SetActorTransform(T, false, nullptr, ETeleportType::ResetPhysics);
        for (TFieldIterator<FProperty> It(A->GetClass()); It; ++It) { FString V; if (It->HasAnyPropertyFlags(CPF_SaveGame) && (*O)->TryGetStringField(It->GetName(), V)) It->ImportText_InContainer(*V, A, A, PPF_None); }
    }
}

void UZloBridgeSubsystem::Obey(const FObject& Order)
{
    if (!Order) return;
    double N = -1; Order->TryGetNumberField(TEXT("id"), N); const int64 Id = static_cast<int64>(N);
    const FString Op = Order->GetStringField(TEXT("op")); const FObject* Given = nullptr;
    const FObject A = Order->TryGetObjectField(TEXT("args"), Given) ? *Given : FObject(MakeShared<FJsonObject>());
    const auto F = [&A](const TCHAR* Name, double Or) { double V = Or; A->TryGetNumberField(Name, V); return V; };
    UWorld* World = GetWorld();
    if (Op == TEXT("pause")) { Hold(true); Answer(Id, Of(Now())); }
    else if (Op == TEXT("resume")) { Hold(false); Answer(Id, Of(Now())); }
    else if (Op == TEXT("step")) { const int64 To = Frame + FMath::Max<int64>(1, F(TEXT("frames"), 1)); Hold(false); Due.Add({ To, [this, Id] { Hold(true); Answer(Id, Of(Now())); } }); }
    else if (Op == TEXT("speed")) { UGameplayStatics::SetGlobalTimeDilation(World, F(TEXT("x"), 1)); Answer(Id, Of(Now())); }
    else if (Op == TEXT("restart") || Op == TEXT("reload")) { Answer(Id, Of(Now())); UGameplayStatics::OpenLevel(World, *UGameplayStatics::GetCurrentLevelName(World)); }
    else if (Op == TEXT("scene")) { Answer(Id, Of(Now())); UGameplayStatics::OpenLevel(World, *A->GetStringField(TEXT("name"))); }
    else if (Op == TEXT("entities") || Op == TEXT("inspect") || Op == TEXT("pick"))
    {
        TArray<TSharedPtr<FJsonValue>> Hits; const TArray<TSharedPtr<FJsonValue>>* R = nullptr; A->TryGetArrayField(TEXT("region"), R);
        FString Wanted; A->TryGetStringField(TEXT("entity"), Wanted); double Least = 1e9;
        for (AActor* X : There())
        {
            FBox2D B; const bool bSeen = Box(X, B);
            if (Op == TEXT("inspect")) { if (Wanted == FString::FromInt(X->GetUniqueID()) || Wanted == X->GetActorNameOrLabel()) { Answer(Id, Of(Describe(X))); return; } continue; }
            if (Op == TEXT("pick") && !bSeen) continue;
            if (Op == TEXT("pick") && R && R->Num() == 4) { const FVector2D Lo((*R)[0]->AsNumber(), (*R)[1]->AsNumber()); if (!B.Intersect(FBox2D(Lo, Lo + FVector2D((*R)[2]->AsNumber(), (*R)[3]->AsNumber())))) continue; }
            else if (Op == TEXT("pick")) { if (!B.IsInside(FVector2D(F(TEXT("x"), 0), F(TEXT("y"), 0))) || B.GetArea() >= Least) continue; Least = B.GetArea(); Hits.Reset(); }
            Hits.Add(Of(Describe(X)));
        }
        if (Op == TEXT("inspect")) { Answer(Id, nullptr, TEXT("nothing is called ") + Wanted); return; }
        const FObject O = MakeShared<FJsonObject>(); O->SetNumberField(TEXT("count"), Hits.Num()); O->SetNumberField(TEXT("at"), At()); O->SetArrayField(TEXT("entities"), Hits);
        Answer(Id, Op == TEXT("pick") && !Hits.Num() ? nullptr : Of(O));
    }
    else if (Op == TEXT("snapshot")) { const FObject S = Snapshot(); Answer(Id, Of(S), S ? TEXT("") : TEXT("no actor has the tag zlo_state")); }
    else if (Op == TEXT("restore") || Op == TEXT("replay"))
    {
        const FObject* State = nullptr; if (A->TryGetObjectField(TEXT("state"), State)) Load(*State);
        Frame = static_cast<int64>(F(TEXT("frame"), Frame)); const int64 To = FMath::Max<int64>(Frame + 1, FMath::RoundToInt64(F(TEXT("until"), At()) * 60 / 1000));
        Hold(false); Due.Add({ To, [this, Id, bState = Op == TEXT("replay")] { Hold(true); const FObject S = bState ? Snapshot() : nullptr; Answer(Id, Of(S ? S : Now())); } });
    }
    else if (Op == TEXT("tune"))
    {
        const FObject* Values = nullptr; if (A->TryGetObjectField(TEXT("values"), Values)) for (const auto& V : (*Values)->Values) if (FTune* T = Tunes().Find(V.Key)) T->Value = V.Value->AsNumber();
        // `null` means all of them, a list those it names.
        if (A->HasField(TEXT("reset")))
        {
            const TArray<TSharedPtr<FJsonValue>>* Named = nullptr; const bool bSome = A->TryGetArrayField(TEXT("reset"), Named);
            for (auto& T : Tunes()) if (!bSome || Named->ContainsByPredicate([&T](const TSharedPtr<FJsonValue>& V) { return V->AsString() == T.Key; })) T.Value.Value = T.Value.First;
        }
        const TArray<TSharedPtr<FJsonValue>>* Done = nullptr; if (A->TryGetArrayField(TEXT("settled"), Done)) for (const auto& V : *Done) if (FTune* T = Tunes().Find(V->AsString())) T->First = T->Value;
        TellTunes(); Answer(Id, MakeShared<FJsonValueBoolean>(true));
    }
    else if (Op == TEXT("shot")) { Shots.Add(Id); Width = 1280; }
    else if (Op == TEXT("stream")) { StreamUntil = Clock + F(TEXT("for_ms"), 7000) / 1000; Fps = F(TEXT("fps"), 30); Width = F(TEXT("width"), 1280); }
    else if (Op == TEXT("say")) { FString Note; A->TryGetStringField(TEXT("note"), Note); UE_LOG(LogTemp, Display, TEXT("ZLO: %s"), *Note); }
    else if (Op == TEXT("highlight")) Answer(Id, MakeShared<FJsonValueBoolean>(true));
    else Answer(Id, nullptr, TEXT("this plugin does not know ") + Op);
}

void UZloBridgeSubsystem::Tick(float Delta)
{
    Clock += FApp::GetDeltaTime();
    if (!UGameplayStatics::IsGamePaused(GetWorld())) { Owed += Delta * 60; const int32 Whole = FMath::FloorToInt(Owed); Frame += Whole; Owed -= Whole; }
    for (int32 I = Due.Num() - 1; I >= 0; I--) if (Due[I].Key <= Frame) { const auto Does = Due[I].Value; Due.RemoveAt(I); Does(); }
    Costs.Add(Num(FApp::GetDeltaTime() * 1000));
    if (Clock - Measured > 0.25)
    {
        const FObject P = MakeShared<FJsonObject>(); P->SetStringField(TEXT("t"), TEXT("perf")); P->SetNumberField(TEXT("at"), At()); P->SetNumberField(TEXT("fps"), Costs.Num() / (Clock - Measured)); P->SetArrayField(TEXT("ms"), Costs);
        P->SetNumberField(TEXT("entities"), GetWorld()->GetActorCount()); P->SetNumberField(TEXT("memory_mb"), FPlatformMemory::GetStats().UsedPhysical / 1048576.0);
        Say(P); Costs.Reset(); Measured = Clock;
        if (Told != Tunes().Num()) { Told = Tunes().Num(); TellTunes(); }
    }
    if (Clock - Kept > 1 && !UGameplayStatics::IsGamePaused(GetWorld())) { Kept = Clock; if (const FObject S = Snapshot()) { S->SetStringField(TEXT("t"), TEXT("snap")); Say(S); } }
    Flush();
    const bool bLive = Clock < StreamUntil || Shots.Num();
    if (!bFilming && (Shots.Num() || Clock - Filmed >= (bLive ? 1 / Fps : 1.0))) { Filmed = Clock; Picture(bLive ? Width : 480); }
}

void UZloBridgeSubsystem::Picture(int32 Wide)
{
    UGameViewportClient* View = GetGameInstance()->GetGameViewportClient(); TArray<FColor> Pixels; FIntPoint Size(0, 0);
    if (View && View->Viewport) { Size = View->Viewport->GetSizeXY(); View->Viewport->ReadPixels(Pixels); }
    if (Pixels.Num())
    {
        const int32 W = FMath::Min(Wide, Size.X), H = FMath::Max(1, Size.Y * W / Size.X); TArray<FColor> Small; Small.SetNumUninitialized(W * H);
        for (int32 Y = 0; Y < H; Y++) for (int32 X = 0; X < W; X++) { FColor C = Pixels[(Y * Size.Y / H) * Size.X + X * Size.X / W]; C.A = 255; Small[Y * W + X] = C; }
        const TSharedPtr<IImageWrapper> Jpg = FModuleManager::LoadModuleChecked<IImageWrapperModule>(TEXT("ImageWrapper")).CreateImageWrapper(EImageFormat::JPEG);
        Jpg->SetRaw(Small.GetData(), Small.Num() * sizeof(FColor), W, H, ERGBFormat::BGRA, 8);
        const FTCHARToUTF8 Head(*FString::Printf(TEXT("{\"key\":\"%s\",\"w\":%d,\"h\":%d}\n"), *Key, W, H)); TArray<uint8> Body(reinterpret_cast<const uint8*>(Head.Get()), Head.Length());
        const auto Packed = Jpg->GetCompressed(78); Body.Append(Packed.GetData(), Packed.Num());
        const auto Request = FHttpModule::Get().CreateRequest(); Request->SetURL(Url + TEXT("/frame")); Request->SetVerb(TEXT("POST")); Request->SetHeader(TEXT("Content-Type"), TEXT("text/plain")); Request->SetContent(Body);
        bFilming = true; Request->OnProcessRequestComplete().BindWeakLambda(this, [this](FHttpRequestPtr, FHttpResponsePtr, bool) { bFilming = false; }); Request->ProcessRequest();
    }
    for (const int64 Id : Shots) Answer(Id, MakeShared<FJsonValueBoolean>(Pixels.Num() > 0));
    Shots.Reset();
}
