# Одни и те же суммы служат для загрузки и повторной сверки перед сборкой каталога.
@{
    Revision = '5eaee0cc9024eb9e9a99469199920c8b7f5cb9ec'
    Build = 'b5907'
    SourceHash = '57b04e08778680fc59979126ec9159d90e6771f918296a7dd6019f7156463529'
    # Локальная сборка стенда из VC/Redist, системные каталоги не используются.
    RuntimeVersion = '14.44.35112'
    Runtime = @{
        'msvcp140.dll' = '0F885B509A685D2BBFA652FED26B5FB31D88FBDAB0A978C641D1C7B8AA460AA9'
        'vcruntime140.dll' = 'D5E4D9A3E835FA679450145D6A7D94E36573A509317111904D9B3712C30D9066'
        'vcruntime140_1.dll' = '1F2D41C4AA5DB0BC33EBF7B66D72943A817D7CE6CBE880502A9403823633093F'
        'vcomp140.dll' = '55ABA23CDCD6484FBB06F4155B8CA75ADFCE7A881F10AFD0C49457165E677164'
    }
    Archives = @{
        cpu = @{
            Name = 'whisper-bin-x64.zip'
            Hash = 'ecca07b277d943e9b9f4712856a144b857271a6b333104e511e1988e80db582b'
        }
        cuda = @{
            Name = 'whisper-bin-win-cuda-12.4.0-x64.zip'
            Hash = '34f872ce724ca1ff0a4afca481853e5ee74250f8cb22153e499f953562846039'
        }
    }
    # Установщик Vulkan SDK для сборки ggml-vulkan в CI, каталог C:\VulkanSDK\<версия>.
    VulkanSdk = @{
        Version = '1.4.313.2'
        Url = 'https://sdk.lunarg.com/sdk/download/1.4.313.2/windows/vulkansdk-windows-X64-1.4.313.2.exe'
        Hash = '34A921D951858274CA8E470E9D0A3B7624DB41216B3908CCEA9F73C8A1B7500E'
    }
    Weights = '5359861c739e955e79d9a303bcbc70fb988958b1'
    Models = @{
        base = '60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe'
        small = '1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b'
        'large-v3-turbo' = '1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69'
    }
}
